# Bloom

A small, modern archive manager for Windows, written in Rust.

## Get the installer
Every push builds `BloomSetup.exe`: open the repository's **Actions** tab, pick the latest
**Windows build** run and download the **BloomSetup** artifact.
The installer is not code-signed, so Windows SmartScreen may warn: **More info → Run anyway**.

## What it does
- Opens ZIP, 7z, RAR/RAR5, ISO, TAR, GZ, BZ2, XZ, Zstandard, CAB, WIM and the other formats
  7-Zip reads, plus LZ4 and Brotli
- Creates 7z and ZIP, with optional password
- Browse, search, extract selected items, test integrity
- Follows your Windows accent color, light/dark mode and reduced-motion setting

## Layout
| Path | Contents |
|---|---|
| `core/` | Archive engine and safety rules (standard library only) |
| `app/` | Slint interface |
| `installer/` | Inno Setup script |

## Test the engine
Set `BLOOM_7Z_LIB` to `7z.dll` (or `7z.so`) and `BLOOM_7Z_BIN` to the `7z` command, then
`cargo test --manifest-path core/Cargo.toml`.

## Known limits (0.1.0)
- On Windows 11 the right-click entries are under **Show more options**
- Compressing several selected items from Explorer opens one window each; drop them on Bloom instead
- Links stored inside archives are not recreated
