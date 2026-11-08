// Bigscreen Beyond udev rule install.
//
// Controlling the Beyond's brightness/fans needs write access to its hidraw
// node. We grant it with a udev rule using `TAG+="uaccess"`, which gives the
// active logged-in user access (no group membership required). Writing to
// /etc/udev/rules.d needs root, so we elevate with `pkexec` (the graphical
// polkit prompt) and reload + re-trigger udev so the running device picks it up.
use std::process::Command;

const RULE_PATH: &str = "/etc/udev/rules.d/70-nemurixr-beyond.rules";
const RULE: &str =
    r#"KERNEL=="hidraw*", SUBSYSTEM=="hidraw", ATTRS{idVendor}=="35bd", ATTRS{idProduct}=="0101", TAG+="uaccess""#;

/// The rule text (also shown in the UI for the manual fallback).
pub fn rule_text() -> String {
    format!("{RULE}\n")
}

/// Quote `s` as a single POSIX shell word ('…', with embedded quotes escaped).
fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// The privileged script: writes the compile-time rule constant (passed inside
/// the script itself, not via any file the user could modify), fixes its mode,
/// then reloads + re-triggers udev. Nothing user-controlled is read as root.
fn install_script() -> String {
    let path = sh_quote(RULE_PATH);
    format!(
        "umask 022 && printf '%s\\n' {rule} > {path} && chmod 0644 {path} && udevadm control --reload-rules && udevadm trigger --subsystem-match=hidraw",
        rule = sh_quote(RULE),
    )
}

/// Install the rule via pkexec, then reload + trigger udev. Blocking (waits on
/// the polkit dialog), so call it off the main thread.
pub fn install() -> Result<(), String> {
    let status = Command::new("pkexec").arg("/bin/sh").arg("-c").arg(install_script()).status();
    match status {
        Ok(s) if s.success() => Ok(()),
        // pkexec: 126 = not authorized / dismissed, 127 = auth could not be obtained.
        Ok(s) if matches!(s.code(), Some(126) | Some(127)) => Err("Authorization was dismissed or denied".to_string()),
        Ok(_) => Err("Failed to install the rule".to_string()),
        Err(e) => Err(format!("Couldn't run pkexec (is polkit installed?): {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn script_embeds_the_rule_safely() {
        let script = install_script();
        assert!(script.contains(&format!("'{RULE}'")), "rule passed as one quoted word");
        assert!(!RULE.contains('\''), "rule needs no quote escaping");
        assert!(script.contains(RULE_PATH));
        assert!(!script.contains("$1") && !script.contains("XDG_RUNTIME_DIR"));
        assert_eq!(sh_quote("a'b"), r"'a'\''b'");
    }
}
