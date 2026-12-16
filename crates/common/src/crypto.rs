use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};
use windows::Win32::Foundation::{HLOCAL, LocalFree};
use windows::Win32::Security::Cryptography::{
    CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
};

type HmacSha256 = Hmac<Sha256>;

pub fn random_bytes<const N: usize>() -> [u8; N] {
    let mut buf = [0u8; N];
    getrandom::getrandom(&mut buf).expect("OS CSPRNG failed");
    buf
}

/// Generates a uniform 6-digit numeric pairing PIN (`000000`..`999999`).
pub fn generate_pin() -> String {
    let limit = u32::MAX - (u32::MAX % 1_000_000);
    loop {
        let val = u32::from_le_bytes(random_bytes::<4>());
        if val < limit {
            return format!("{:06}", val % 1_000_000);
        }
    }
}

/// Constant-time equality check for MACs and auth proofs.
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

pub fn sha256_bytes(data: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(data);
    let mut out = [0u8; 32];
    out.copy_from_slice(&h.finalize());
    out
}

pub fn hmac_sha256(key: &[u8], parts: &[&[u8]]) -> [u8; 32] {
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC accepts any key size");
    for p in parts {
        mac.update(p);
    }
    let res = mac.finalize().into_bytes();
    let mut out = [0u8; 32];
    out.copy_from_slice(&res);
    out
}

/// Stretches a 6-digit PIN + handshake nonces into a 32-byte key (50k SHA-256 rounds).
pub fn derive_pin_key(pin: &str, host_nonce: &[u8; 32], viewer_nonce: &[u8; 32]) -> [u8; 32] {
    let mut cur = hmac_sha256(
        b"desklink-v2-pin-salt",
        &[pin.trim().as_bytes(), host_nonce, viewer_nonce],
    );
    for round in 0u32..50_000 {
        let mut h = Sha256::new();
        h.update(cur);
        h.update(round.to_le_bytes());
        h.update(host_nonce);
        cur.copy_from_slice(&h.finalize());
    }
    cur
}

#[derive(Clone, Debug)]
pub struct SessionKeys {
    pub host_to_viewer: [u8; 32],
    pub viewer_to_host: [u8; 32],
    pub cursor_key: [u8; 32],
    pub viewer_proof: [u8; 32],
    pub host_proof: [u8; 32],
    /// Derived persistent pairing key saved on both sides after a successful PIN pairing.
    pub paired_key: [u8; 32],
}

pub fn derive_session_keys(
    base_key: &[u8; 32],
    host_nonce: &[u8; 32],
    viewer_nonce: &[u8; 32],
) -> SessionKeys {
    let expand = |label: &[u8]| hmac_sha256(base_key, &[label, host_nonce, viewer_nonce]);
    SessionKeys {
        host_to_viewer: expand(b"dlk2-h2v"),
        viewer_to_host: expand(b"dlk2-v2h"),
        cursor_key: expand(b"dlk2-cur"),
        viewer_proof: expand(b"dlk2-auth-viewer"),
        host_proof: expand(b"dlk2-auth-host"),
        paired_key: expand(b"dlk2-paired-master"),
    }
}

pub fn dpapi_protect(plain: &[u8]) -> Result<Vec<u8>, String> {
    if plain.is_empty() {
        return Ok(Vec::new());
    }
    let input = CRYPT_INTEGER_BLOB {
        cbData: plain.len() as u32,
        pbData: plain.as_ptr() as *mut u8,
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    unsafe {
        CryptProtectData(
            &input,
            None,
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
        .map_err(|e| format!("CryptProtectData: {e}"))?;
        let slice = std::slice::from_raw_parts(output.pbData, output.cbData as usize);
        let result = slice.to_vec();
        let _ = LocalFree(HLOCAL(output.pbData as _));
        Ok(result)
    }
}

pub fn dpapi_unprotect(cipher: &[u8]) -> Result<Vec<u8>, String> {
    if cipher.is_empty() {
        return Ok(Vec::new());
    }
    let input = CRYPT_INTEGER_BLOB {
        cbData: cipher.len() as u32,
        pbData: cipher.as_ptr() as *mut u8,
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    unsafe {
        CryptUnprotectData(
            &input,
            None,
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
        .map_err(|e| format!("CryptUnprotectData: {e}"))?;
        let slice = std::slice::from_raw_parts(output.pbData, output.cbData as usize);
        let result = slice.to_vec();
        let _ = LocalFree(HLOCAL(output.pbData as _));
        Ok(result)
    }
}

pub fn save_dpapi_key(filename: &str, key: &[u8; 32]) -> Result<(), String> {
    let dir = crate::data_dir()?;
    let protected = dpapi_protect(key)?;
    let tmp = dir.join(format!("{filename}.tmp"));
    let dst = dir.join(filename);
    std::fs::write(&tmp, &protected).map_err(|e| format!("write key: {e}"))?;
    let _ = std::fs::remove_file(&dst);
    std::fs::rename(&tmp, &dst).map_err(|e| format!("rename key: {e}"))?;
    Ok(())
}

pub fn load_dpapi_key(filename: &str) -> Option<[u8; 32]> {
    let dir = crate::data_dir().ok()?;
    let bytes = std::fs::read(dir.join(filename)).ok()?;
    let plain = dpapi_unprotect(&bytes).ok()?;
    if plain.len() != 32 {
        return None;
    }
    let mut key = [0u8; 32];
    key.copy_from_slice(&plain);
    Some(key)
}

pub fn delete_dpapi_key(filename: &str) {
    if let Ok(dir) = crate::data_dir() {
        let _ = std::fs::remove_file(dir.join(filename));
    }
}

/// Multi-device DPAPI key store (backwards-compatible with single-key `legacy_file`).
pub fn load_dpapi_key_list(list_file: &str, legacy_file: &str) -> Vec<[u8; 32]> {
    let mut keys = Vec::new();
    if let Ok(dir) = crate::data_dir() {
        if let Ok(bytes) = std::fs::read(dir.join(list_file)) {
            if let Ok(plain) = dpapi_unprotect(&bytes) {
                for &k in plain.as_chunks::<32>().0 {
                    if !keys.contains(&k) {
                        keys.push(k);
                    }
                }
            }
        }
    }
    if keys.is_empty() {
        if let Some(legacy) = load_dpapi_key(legacy_file) {
            keys.push(legacy);
        }
    }
    keys
}

pub fn save_dpapi_key_list(list_file: &str, keys: &[[u8; 32]]) -> Result<(), String> {
    let dir = crate::data_dir()?;
    let mut flat = Vec::with_capacity(keys.len() * 32);
    for k in keys {
        flat.extend_from_slice(k);
    }
    let protected = dpapi_protect(&flat)?;
    let tmp = dir.join(format!("{list_file}.tmp"));
    let dst = dir.join(list_file);
    std::fs::write(&tmp, &protected).map_err(|e| format!("write key list: {e}"))?;
    let _ = std::fs::remove_file(&dst);
    std::fs::rename(&tmp, &dst).map_err(|e| format!("rename key list: {e}"))?;
    Ok(())
}

/// DTLS-fingerprint-bound HMAC-SHA256 proof for Web Viewer auth inside the encrypted DataChannel.
/// Binding both DTLS fingerprints prevents active LAN MITM certificate substitution even over HTTP signaling.
pub fn derive_web_auth_proof(
    pin: &str,
    host_nonce_hex: &str,
    client_nonce_hex: &str,
    host_dtls_fp: &str,
    client_dtls_fp: &str,
) -> [u8; 32] {
    hmac_sha256(
        pin.trim().as_bytes(),
        &[
            b"dlk2-web-auth|",
            host_nonce_hex.as_bytes(),
            b"|",
            client_nonce_hex.as_bytes(),
            b"|",
            host_dtls_fp.to_ascii_uppercase().as_bytes(),
            b"|",
            client_dtls_fp.to_ascii_uppercase().as_bytes(),
        ],
    )
}

pub fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        s.push(HEX[(b >> 4) as usize] as char);
        s.push(HEX[(b & 0x0F) as usize] as char);
    }
    s
}

pub fn hex_decode_32(s: &str) -> Option<[u8; 32]> {
    let b = s.trim().as_bytes();
    if b.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for i in 0..32 {
        let hi = hex_nibble(b[i * 2])?;
        let lo = hex_nibble(b[i * 2 + 1])?;
        out[i] = (hi << 4) | lo;
    }
    Some(out)
}

fn hex_nibble(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pin_and_session_keys_match() {
        let pin = generate_pin();
        assert_eq!(pin.len(), 6);
        assert!(pin.chars().all(|c| c.is_ascii_digit()));

        let hn = random_bytes::<32>();
        let vn = random_bytes::<32>();
        let k1 = derive_pin_key(&pin, &hn, &vn);
        let k2 = derive_pin_key(&pin, &hn, &vn);
        assert!(ct_eq(&k1, &k2));

        let wrong = derive_pin_key("000000", &hn, &vn);
        if pin != "000000" {
            assert!(!ct_eq(&k1, &wrong));
        }

        let s1 = derive_session_keys(&k1, &hn, &vn);
        let s2 = derive_session_keys(&k2, &hn, &vn);
        assert!(ct_eq(&s1.host_to_viewer, &s2.host_to_viewer));
        assert!(!ct_eq(&s1.host_to_viewer, &s1.viewer_to_host));
    }

    #[test]
    fn dpapi_roundtrip() {
        let secret = random_bytes::<32>();
        let enc = dpapi_protect(&secret).expect("dpapi protect");
        assert_ne!(&enc[..], &secret[..]);
        let dec = dpapi_unprotect(&enc).expect("dpapi unprotect");
        assert_eq!(&dec[..], &secret[..]);
        assert!(dpapi_protect(&[]).unwrap().is_empty());
        assert!(dpapi_unprotect(&[]).unwrap().is_empty());
    }

    #[test]
    fn dpapi_multi_device_key_list_and_web_auth_vector() {
        let list_name = format!("test_keys_{}.bin", std::process::id());
        let legacy_name = format!("test_legacy_{}.key", std::process::id());
        delete_dpapi_key(&list_name);
        delete_dpapi_key(&legacy_name);

        let k1 = random_bytes::<32>();
        let k2 = random_bytes::<32>();
        save_dpapi_key_list(&list_name, &[k1, k2]).expect("save key list");
        let loaded = load_dpapi_key_list(&list_name, &legacy_name);
        assert_eq!(loaded, vec![k1, k2]);
        delete_dpapi_key(&list_name);
        delete_dpapi_key(&legacy_name);

        // Cross-language canonical vector matching pure-JS HMAC-SHA256 in web_client.html
        let proof = derive_web_auth_proof("123456", "0011", "2233", "aa:bb", "cc:dd");
        assert_eq!(
            hex_encode(&proof),
            "f5199abc4d19b57343c66f832c1ec220b740ed24264a5898815825b0e887dd17"
        );
        assert_eq!(hex_decode_32("short"), None);
        assert_eq!(hex_decode_32(&"z".repeat(64)), None);
        assert!(!ct_eq(&[1, 2], &[1, 2, 3]));
    }
}
