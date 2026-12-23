//! Runs against the real 7-Zip library.
//! BLOOM_7Z_LIB points at 7z.dll / 7z.so, BLOOM_7Z_BIN at the 7z command used to make fixtures.
use bloom_core::*;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

fn lib() -> Arc<Library> {
    let path = std::env::var("BLOOM_7Z_LIB").expect("set BLOOM_7Z_LIB");
    Arc::new(Library::load(Path::new(&path)).unwrap())
}

fn scratch(name: &str) -> PathBuf {
    static N: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!("bloom-test-{}-{}-{name}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn seven(dir: &Path, args: &[&str]) {
    let bin = std::env::var("BLOOM_7Z_BIN").expect("set BLOOM_7Z_BIN");
    let out = Command::new(bin).current_dir(dir).args(args).output().unwrap();
    assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stdout));
}

/// data/a.txt, data/sub/b.bin, data/ünï.txt
fn sample(dir: &Path) {
    fs::create_dir_all(dir.join("data/sub")).unwrap();
    fs::write(dir.join("data/a.txt"), "hello bloom\n".repeat(500)).unwrap();
    fs::write(dir.join("data/sub/b.bin"), (0..200_000u32).map(|i| (i * 7 % 251) as u8).collect::<Vec<_>>()).unwrap();
    fs::write(dir.join("data/ünï.txt"), "unicode").unwrap();
}

fn same(a: &Path, b: &Path) {
    for f in ["a.txt", "sub/b.bin", "ünï.txt"] {
        assert_eq!(fs::read(a.join(f)).unwrap(), fs::read(b.join(f)).unwrap(), "{f}");
    }
}

fn control() -> Arc<Control> {
    Arc::new(Control::default())
}

fn extract(archive: &mut Archive, to: &Path, overwrite: Overwrite) -> Result<ExtractReport> {
    archive.extract(&ExtractOptions { destination: to.into(), selection: None, overwrite }, &control())
}

fn roundtrip(file: &str, password: Option<&str>) {
    let dir = scratch("rt");
    sample(&dir);
    let mut a = Archive::open(lib(), &dir.join(file_after_make(&dir, file, password)), password, &control()).unwrap();
    let report = extract(&mut a, &dir.join("out"), Overwrite::KeepBoth).unwrap();
    assert!(report.failed.is_empty(), "{file}: {:?}", report.failed);
    same(&dir.join("data"), &dir.join("out/data"));
}

fn file_after_make(dir: &Path, file: &str, password: Option<&str>) -> String {
    let flag = password.map(|p| format!("-p{p}"));
    if let Some(inner) = file.strip_suffix(".gz").or_else(|| file.strip_suffix(".xz")).or_else(|| file.strip_suffix(".bz2")) {
        seven(dir, &["a", inner, "data"]);
        seven(dir, &["a", file, inner]);
    } else {
        let mut args = vec!["a", file, "data"];
        if let Some(f) = &flag {
            args.push(f);
        }
        seven(dir, &args);
    }
    file.to_string()
}

#[test]
fn formats_extract() {
    for file in ["t.7z", "t.zip", "t.tar", "t.wim", "t.tar.gz", "t.tar.xz", "t.tar.bz2"] {
        roundtrip(file, None);
    }
    roundtrip("p.7z", Some("sécret"));
    roundtrip("p.zip", Some("secret"));
}

#[test]
fn split_volumes() {
    let dir = scratch("split");
    sample(&dir);
    seven(&dir, &["a", "-mx0", "-v64k", "v.7z", "data"]);
    assert!(dir.join("v.7z.002").exists());
    let mut a = Archive::open(lib(), &dir.join("v.7z.001"), None, &control()).unwrap();
    extract(&mut a, &dir.join("out"), Overwrite::KeepBoth).unwrap();
    same(&dir.join("data"), &dir.join("out/data"));
}

#[test]
fn passwords() {
    let dir = scratch("pw");
    sample(&dir);
    seven(&dir, &["a", "h.7z", "data", "-ppw", "-mhe=on"]);
    seven(&dir, &["a", "n.zip", "data", "-ppw"]);
    let open = |f: &str, p| Archive::open(lib(), &dir.join(f), p, &control());
    assert!(matches!(open("h.7z", None), Err(Error::PasswordRequired)));
    assert!(matches!(open("h.7z", Some("no")), Err(Error::WrongPassword)));
    let mut zip = open("n.zip", None).unwrap();
    assert!(zip.has_encrypted_entries());
    assert!(matches!(extract(&mut zip, &dir.join("o1"), Overwrite::KeepBoth), Err(Error::PasswordRequired)));
    zip.set_password("no");
    assert!(matches!(extract(&mut zip, &dir.join("o2"), Overwrite::KeepBoth), Err(Error::WrongPassword)));
}

#[test]
fn overwrite_policies() {
    let dir = scratch("ow");
    sample(&dir);
    seven(&dir, &["a", "t.zip", "data"]);
    let out = dir.join("out");
    fs::create_dir_all(out.join("data")).unwrap();
    fs::write(out.join("data/a.txt"), "mine").unwrap();
    let mut a = Archive::open(lib(), &dir.join("t.zip"), None, &control()).unwrap();
    let r = extract(&mut a, &out, Overwrite::Skip).unwrap();
    assert_eq!(r.skipped, 1);
    assert_eq!(fs::read_to_string(out.join("data/a.txt")).unwrap(), "mine");
    extract(&mut a, &out, Overwrite::KeepBoth).unwrap();
    assert_eq!(fs::read_to_string(out.join("data/a.txt")).unwrap(), "mine");
    assert!(out.join("data/a (2).txt").exists());
    extract(&mut a, &out, Overwrite::Replace).unwrap();
    assert_ne!(fs::read_to_string(out.join("data/a.txt")).unwrap(), "mine");
}

/// A stored ZIP written by hand, so the names can be hostile.
fn raw_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    fn crc(d: &[u8]) -> u32 {
        !d.iter().fold(!0u32, |c, &b| (0..8).fold(c ^ u32::from(b), |c, _| (c >> 1) ^ (0xEDB8_8320 & (c & 1).wrapping_neg())))
    }
    let (mut z, mut dir) = (Vec::new(), Vec::new());
    for (name, data) in entries {
        let offset = z.len() as u32;
        let mut common = Vec::new();
        for v in [20u16, 0, 0, 0, 0x21] {
            common.extend(v.to_le_bytes());
        }
        for v in [crc(data), data.len() as u32, data.len() as u32] {
            common.extend(v.to_le_bytes());
        }
        common.extend((name.len() as u16).to_le_bytes());
        common.extend(0u16.to_le_bytes());
        z.extend(0x0403_4b50u32.to_le_bytes());
        z.extend(&common);
        z.extend(name.as_bytes());
        z.extend(*data);
        dir.extend(0x0201_4b50u32.to_le_bytes());
        dir.extend(20u16.to_le_bytes());
        dir.extend(&common);
        dir.extend([0u8; 10]);
        dir.extend(offset.to_le_bytes());
        dir.extend(name.as_bytes());
    }
    let start = z.len() as u32;
    let (n, len) = (entries.len() as u16, dir.len() as u32);
    z.extend(dir);
    z.extend(0x0605_4b50u32.to_le_bytes());
    for v in [0, 0, n, n] {
        z.extend(v.to_le_bytes());
    }
    z.extend(len.to_le_bytes());
    z.extend(start.to_le_bytes());
    z.extend(0u16.to_le_bytes());
    z
}

#[test]
fn hostile_names_stay_inside() {
    let dir = scratch("evil");
    let zip = raw_zip(&[("../escape.txt", b"x"), ("a/../../escape2.txt", b"x"), ("/abs.txt", b"x"), ("ok.txt", b"fine")]);
    fs::write(dir.join("e.zip"), zip).unwrap();
    let out = dir.join("deep/out");
    let mut a = Archive::open(lib(), &dir.join("e.zip"), None, &control()).unwrap();
    let r = extract(&mut a, &out, Overwrite::Replace).unwrap();
    assert!(out.join("ok.txt").exists());
    assert!(!dir.join("deep/escape.txt").exists() && !dir.join("deep/escape2.txt").exists() && !dir.join("escape2.txt").exists());
    assert!(!Path::new("/abs.txt").exists());
    assert!(r.files >= 1, "{r:?}");
}

#[cfg(unix)]
#[test]
fn links_in_destination_are_not_followed() {
    let dir = scratch("link");
    fs::write(dir.join("e.zip"), raw_zip(&[("d/f.txt", b"x")])).unwrap();
    fs::create_dir_all(dir.join("out")).unwrap();
    fs::create_dir_all(dir.join("elsewhere")).unwrap();
    std::os::unix::fs::symlink(dir.join("elsewhere"), dir.join("out/d")).unwrap();
    let mut a = Archive::open(lib(), &dir.join("e.zip"), None, &control()).unwrap();
    let r = extract(&mut a, &dir.join("out"), Overwrite::Replace).unwrap();
    assert_eq!(r.failed.len(), 1);
    assert!(!dir.join("elsewhere/f.txt").exists());
}

#[test]
fn damaged_data_leaves_nothing_behind() {
    let dir = scratch("bad");
    let mut zip = raw_zip(&[("f.txt", b"abcdefgh")]);
    let at = zip.windows(8).position(|w| w == b"abcdefgh").unwrap();
    zip[at] = b'Z';
    fs::write(dir.join("b.zip"), zip).unwrap();
    let mut a = Archive::open(lib(), &dir.join("b.zip"), None, &control()).unwrap();
    let r = extract(&mut a, &dir.join("out"), Overwrite::Replace).unwrap();
    assert_eq!(r.failed.len(), 1);
    assert_eq!(fs::read_dir(dir.join("out")).unwrap().count(), 0);
    assert_eq!(a.test(&control()).unwrap().failed.len(), 1);
}

#[test]
fn not_an_archive() {
    let dir = scratch("no");
    fs::write(dir.join("x.zip"), "plain text").unwrap();
    assert!(matches!(Archive::open(lib(), &dir.join("x.zip"), None, &control()), Err(Error::Unsupported)));
}

#[test]
fn create_then_read_back() {
    for (format, password) in [(CreateFormat::SevenZ, None), (CreateFormat::Zip, None), (CreateFormat::SevenZ, Some("pä")), (CreateFormat::Zip, Some("pw"))] {
        let dir = scratch("new");
        sample(&dir);
        let options = CreateOptions {
            output: dir.join(format!("new.{}", format.extension())),
            inputs: vec![dir.join("data")],
            format,
            level: 5,
            password: password.map(str::to_owned),
        };
        let made = create(&lib(), &options, &control()).unwrap();
        let mut a = Archive::open(lib(), &made, password, &control()).unwrap();
        assert_eq!(a.has_encrypted_entries(), password.is_some());
        extract(&mut a, &dir.join("out"), Overwrite::KeepBoth).unwrap();
        same(&dir.join("data"), &dir.join("out/data"));
        // A second run must not replace the first archive.
        assert_ne!(create(&lib(), &options, &control()).unwrap(), made);
    }
}

#[test]
fn cancel_stops_and_cleans_up() {
    let dir = scratch("cancel");
    sample(&dir);
    let c = control();
    c.cancel.store(true, Ordering::Relaxed);
    let options = CreateOptions { output: dir.join("c.7z"), inputs: vec![dir.join("data")], format: CreateFormat::SevenZ, level: 1, password: None };
    assert!(matches!(create(&lib(), &options, &c), Err(Error::Cancelled)));
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
}
