use std::fmt::Write;

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use p256::SecretKey;
use rand::{RngCore, rngs::OsRng};

use super::{error::OnceError, model::Keys};

impl Keys {
    pub fn regenerate(&mut self, secret_key_base: bool, vapid: bool) {
        if secret_key_base {
            let mut bytes = [0_u8; 32];
            OsRng.fill_bytes(&mut bytes);
            let mut hex = String::with_capacity(bytes.len() * 2);
            for byte in bytes {
                let _ = write!(hex, "{byte:02x}");
            }
            self.secret_key_base = hex;
        }
        if vapid {
            let secret = SecretKey::random(&mut OsRng);
            self.vapid_public_key = URL_SAFE_NO_PAD.encode(secret.public_key().to_sec1_bytes());
            self.vapid_private_key = URL_SAFE_NO_PAD.encode(secret.to_bytes());
        }
    }

    pub fn set_vapid_key(&mut self, private_key: &str) -> Result<(), OnceError> {
        let private_key = private_key
            .trim()
            .replace('+', "-")
            .replace('/', "_")
            .trim_end_matches('=')
            .to_owned();
        let bytes = URL_SAFE_NO_PAD
            .decode(private_key)
            .map_err(|error| OnceError::Io(format!("invalid VAPID private key: {error}")))?;
        let secret = SecretKey::from_slice(&bytes)
            .map_err(|error| OnceError::Io(format!("invalid VAPID private key: {error}")))?;
        self.vapid_private_key = URL_SAFE_NO_PAD.encode(secret.to_bytes());
        self.vapid_public_key = URL_SAFE_NO_PAD.encode(secret.public_key().to_sec1_bytes());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::Keys;

    #[test]
    fn generates_stable_once_key_encodings() {
        let mut keys = Keys::default();
        keys.regenerate(true, true);
        assert_eq!(keys.secret_key_base.len(), 64);
        assert_eq!(keys.vapid_public_key.len(), 87);
        assert_eq!(keys.vapid_private_key.len(), 43);
        assert!(!keys.vapid_public_key.contains('='));
        assert!(!keys.vapid_private_key.contains('='));
    }

    #[test]
    fn sets_vapid_public_key_from_private_key() {
        let mut keys = Keys::default();
        keys.regenerate(false, true);
        let private_key = keys.vapid_private_key.clone();
        let public_key = keys.vapid_public_key.clone();
        keys.set_vapid_key(&private_key).unwrap();
        assert_eq!(keys.vapid_private_key, private_key);
        assert_eq!(keys.vapid_public_key, public_key);
        assert!(keys.set_vapid_key("invalid").is_err());
    }
}
