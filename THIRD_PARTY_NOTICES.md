# Third-Party Notices

This repository embeds and references the following third-party open-source components. Each component remains subject to its respective license terms.

---

## 1. PawnIO.Modules (`AMDFamily17.bin`, `IntelMSR.bin`)

- **Files**: `assets/pawnio/AMDFamily17.bin`, `assets/pawnio/IntelMSR.bin`
- **Source**: [namazso/PawnIO.Modules](https://github.com/namazso/PawnIO.Modules) (v0.2.12)
- **License**: GNU Lesser General Public License v2.1 or later (`LGPL-2.1-or-later`)
- **Notes**: Signed PawnIO bytecode modules loaded at runtime by the user-installed `PawnIO` kernel driver (`PawnIOLib.dll`) to read AMD SMN thermal sensors and CPU MSR power counters without relying on insecure unsigned drivers.

---

## 2. JetBrains Mono Font

- **Files**: `assets/fonts/JetBrainsMono-Bold.ttf`, `assets/fonts/JetBrainsMono-SemiBold.ttf`
- **Source**: [JetBrains/JetBrainsMono](https://github.com/JetBrains/JetBrainsMono)
- **Copyright**: Copyright 2020 The JetBrains Mono Project Authors
- **License**: SIL Open Font License 1.1 (`OFL-1.1`)

---

## 3. Protocol Reference

- **Project**: [syntensa/libre-panel](https://github.com/syntensa/libre-panel) (`docs/protocol/valkyrie.md`)
- **Notes**: Referenced for the Valkyrie 480×480 WinUSB packet framing and command opcode documentation.

---

## 4. Rust Crate Dependencies

Direct and transitive Rust crates declared in `Cargo.toml` (`eframe`, `egui`, `image`, `ab_glyph`, `tray-icon`, `rfd`, `windows`, `serde`, `toml`, `parking_lot`, `crossbeam-channel`, `anyhow`, `tracing`, etc.) are licensed under their respective MIT / Apache-2.0 / Zlib licenses as specified in each crate's manifest.
