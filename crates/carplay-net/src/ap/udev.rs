//! The permanent udev rule that keeps NetworkManager off the access point's virtual
//! interfaces.
//!
//! Without it, the access point writes a runtime rule for its interface under
//! `/run/udev/rules.d` before creating it, which needs root. A receiver run by a normal
//! user relies on this rule instead: installed once (by root) at
//! [`PERSISTENT_RULE_PATH`], it covers every interface whose name starts with
//! [`PERSISTENT_RULE_PREFIX`].

use std::path::Path;

/// Where the permanent rule lives.
pub const PERSISTENT_RULE_PATH: &str = "/etc/udev/rules.d/90-carplay-net.rules";

/// Interface names the permanent rule covers start with this.
pub const PERSISTENT_RULE_PREFIX: &str = "carplay";

/// The rule's line.
const RULE_LINE: &str = "ACTION==\"add|change\", SUBSYSTEM==\"net\", KERNEL==\"carplay*\", \
                         ENV{NM_UNMANAGED}=\"1\"";

/// Contents of the permanent rule file.
pub fn persistent_rule() -> String {
    format!(
        "# Installed by `carplay setup`: NetworkManager leaves the CarPlay receiver's access\n\
         # point interfaces (carplay*) alone, so the receiver needs no root to keep it off them.\n\
         {RULE_LINE}\n"
    )
}

/// Whether the rule file at `path` is the permanent rule and covers `interface`.
pub fn persistent_rule_covers(path: &Path, interface: &str) -> bool {
    interface.starts_with(PERSISTENT_RULE_PREFIX)
        && std::fs::read_to_string(path).is_ok_and(|text| text.lines().any(|l| l == RULE_LINE))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rule_text() {
        assert_eq!(
            persistent_rule(),
            "# Installed by `carplay setup`: NetworkManager leaves the CarPlay receiver's access\n\
             # point interfaces (carplay*) alone, so the receiver needs no root to keep it off them.\n\
             ACTION==\"add|change\", SUBSYSTEM==\"net\", KERNEL==\"carplay*\", ENV{NM_UNMANAGED}=\"1\"\n"
        );
    }

    #[test]
    fn covers_only_its_names_when_installed() {
        let path = std::env::temp_dir().join(format!("carplay-udev-{}.rules", std::process::id()));
        assert!(!persistent_rule_covers(&path, "carplay0"));
        std::fs::write(&path, persistent_rule()).unwrap();
        assert!(persistent_rule_covers(&path, "carplay0"));
        assert!(persistent_rule_covers(&path, "carplay-ap"));
        assert!(!persistent_rule_covers(&path, "ap0"));
        std::fs::write(&path, "# something else\n").unwrap();
        assert!(!persistent_rule_covers(&path, "carplay0"));
        std::fs::remove_file(&path).unwrap();
    }
}
