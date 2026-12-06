//! wpa_supplicant's settings for a network, from an SSID and a passphrase that come from a user or a file.
use std::io;

fn invalid(why: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, why)
}

/// The key settings, as SET_NETWORK takes them and a network block has them: open without `psk`; WPA2 or WPA3
/// (SAE) for a passphrase of 8 to 63 characters, WPA2 for a 256-bit key in 64 hex digits.
pub fn key(psk: Option<&str>) -> io::Result<Vec<(&'static str, String)>> {
    let Some(p) = psk else { return Ok(vec![("key_mgmt", "NONE".into())]) };
    if p.len() == 64 && p.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Ok(vec![("psk", p.into()), ("key_mgmt", "WPA-PSK WPA-PSK-SHA256".into())]);
    }
    if !(8..=63).contains(&p.len()) {
        return Err(invalid("a passphrase has 8 to 63 characters"));
    }
    // wpa_supplicant ends a quoted value at its last quote, but in a configuration file (2.10's) a `#` after the
    // second quote of the line starts a comment.
    if p.chars().any(|c| c.is_control()) || p.split_once('"').is_some_and(|(_, after)| after.contains('#')) {
        return Err(invalid("a passphrase has no control characters, nor a # after a quote"));
    }
    Ok(vec![("psk", format!("\"{p}\"")), ("key_mgmt", "WPA-PSK WPA-PSK-SHA256 SAE".into()), ("ieee80211w", "1".into())])
}

/// The SSID as wpa_supplicant takes any: in hex.
pub fn ssid(ssid: &[u8]) -> io::Result<String> {
    if !(1..=32).contains(&ssid.len()) {
        return Err(invalid("an SSID has 1 to 32 bytes"));
    }
    Ok(ssid.iter().map(|b| format!("{b:02x}")).collect())
}

/// A `network={...}` block for a configuration file; hidden networks are found too.
pub fn network(ssid: &[u8], psk: Option<&str>) -> io::Result<String> {
    let mut s = format!("network={{\n\tssid={}\n\tscan_ssid=1\n", self::ssid(ssid)?);
    for (k, v) in key(psk)? {
        s += &format!("\t{k}={v}\n");
    }
    Ok(s + "}\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks() {
        assert_eq!(
            network(b"Home Net", Some("correct horse")).unwrap(),
            "network={\n\tssid=486f6d65204e6574\n\tscan_ssid=1\n\tpsk=\"correct horse\"\n\t\
             key_mgmt=WPA-PSK WPA-PSK-SHA256 SAE\n\tieee80211w=1\n}\n"
        );
        assert_eq!(network(b"Hi", None).unwrap(), "network={\n\tssid=4869\n\tscan_ssid=1\n\tkey_mgmt=NONE\n}\n");
        let hex = "0123456789abcdef".repeat(4);
        assert!(
            network(b"x", Some(&hex)).unwrap().contains(&format!("\tpsk={hex}\n\tkey_mgmt=WPA-PSK WPA-PSK-SHA256\n}}"))
        );
    }

    #[test]
    fn refused() {
        for p in ["short", &"x".repeat(64), "12345678\"#x", "12345678\nnetwork={", "12345678\0", "1234567\u{7f}"] {
            assert!(key(Some(p)).is_err(), "{p:?}");
        }
        assert!(network(b"", None).is_err() && network(&[b'a'; 33], None).is_err());
        assert!(key(Some("café au lait")).is_ok());
        assert_eq!(key(Some("pa#ss\"wo\"rd")).unwrap()[0].1, "\"pa#ss\"wo\"rd\"");
    }
}
