//! `sw8shop peer allow`: lets a phone in with its own key, and only to `peer serve`.

use anyhow::bail;

pub fn allow(name: &str, key: &str) -> anyhow::Result<()> {
    // Both go into authorized_keys, where a space, a quote or a line break could add options or a key.
    let fine = |c: char| c.is_ascii_alphanumeric() || "._-".contains(c);
    if name.is_empty() || name.len() > 64 || !name.chars().all(fine) {
        bail!("a name has 1 to 64 letters, digits, '.', '_' or '-'");
    }
    if key.is_empty() || !key.chars().all(|c| c.is_ascii_alphanumeric() || "+/=".contains(c)) {
        bail!("{key:?} is not the text of a public key");
    }
    Ok(sw8_daemon::let_phone_in(name, key)?)
}
