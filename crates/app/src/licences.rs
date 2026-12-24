// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The third-party licence list for the About section, built into the
//! binary from the register in `docs/third-party.md`: the rows of its
//! "Libraries" table whose status says they are in use. Planned
//! components, external programs and web services are left out.

/// The register, as written.
const REGISTER: &str = include_str!("../../../docs/third-party.md");

/// One component the app uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Component {
    /// Its name, as the register writes it.
    pub name: String,
    /// Its licence.
    pub licence: String,
}

/// The components in use, in register order. The register is read once,
/// on first use, not on every frame About is drawn.
#[must_use]
pub fn components() -> &'static [Component] {
    static PARSED: std::sync::LazyLock<Vec<Component>> =
        std::sync::LazyLock::new(|| parse(REGISTER));
    &PARSED
}

fn parse(register: &str) -> Vec<Component> {
    let mut out = Vec::new();
    let mut in_libraries = false;
    for line in register.lines() {
        if let Some(heading) = line.strip_prefix("## ") {
            in_libraries = heading.trim() == "Libraries";
            continue;
        }
        if !in_libraries || !line.starts_with('|') {
            continue;
        }
        let cells: Vec<&str> = line.trim_matches('|').split('|').map(str::trim).collect();
        let [name, licence, _, status] = cells[..] else {
            continue;
        };
        if status.starts_with("in use") {
            out.push(Component {
                name: name.to_owned(),
                licence: licence.to_owned(),
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_libraries_in_use_are_listed() {
        let text = "\
# Register
## Libraries
| Component | Licence | Use | Status |
|---|---|---|---|
| Alpha | MIT | x | in use (app) |
| Beta | MIT | x | planned (M3) |
| Gamma | Apache-2.0 | x | in use (M1) |
## Web services
| Service | Terms | Use | Status |
|---|---|---|---|
| Delta | terms | x | in use (`tracker`) |
";
        let names: Vec<_> = parse(text).into_iter().map(|c| c.name).collect();
        assert_eq!(names, ["Alpha", "Gamma"]);
    }

    #[test]
    fn the_built_in_register_lists_the_ui_framework() {
        let list = components();
        assert!(list.len() > 10, "{list:?}");
        assert!(
            list.iter()
                .any(|c| c.name.starts_with("GPUI") && c.licence == "Apache-2.0"),
            "{list:?}"
        );
        assert!(list.iter().all(|c| !c.licence.is_empty()));
    }

    #[test]
    fn the_register_is_read_once() {
        assert!(std::ptr::eq(components(), components()));
    }
}
