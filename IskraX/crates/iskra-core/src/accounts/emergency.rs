//! Separate application PIN verifier for a local emergency lock. The system
//! authentication passcode stays entirely within the operating system.

use argon2::{Algorithm, Argon2, Params, Version};
use hkdf::Hkdf;
use sha2::Sha256;
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

use super::{AccountError, Digest};

pub fn derive(pin: &[u8], salt: &[u8; 16]) -> Result<Zeroizing<Digest>, AccountError> {
    if !(6..=12).contains(&pin.len()) || !pin.iter().all(u8::is_ascii_digit) {
        return Err(AccountError::Format);
    }
    let params = Params::new(65_536, 3, 4, Some(32)).map_err(|_| AccountError::Crypto)?;
    let mut intermediate = Zeroizing::new([0; 32]);
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into(pin, salt, &mut intermediate[..])
        .map_err(|_| AccountError::Crypto)?;
    let mut verifier = Zeroizing::new([0; 32]);
    Hkdf::<Sha256>::new(None, &intermediate[..])
        .expand(b"iskra-x/local-emergency-pin/v1", &mut verifier[..])
        .map_err(|_| AccountError::Crypto)?;
    Ok(verifier)
}

pub fn verify(pin: &[u8], salt: &[u8; 16], expected: &Digest) -> Result<bool, AccountError> {
    Ok(bool::from(derive(pin, salt)?.ct_eq(expected)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emergency_pin_is_numeric_and_bound_to_its_local_salt() {
        let verifier = derive(b"604754", &[1; 16]).unwrap();
        assert_eq!(verify(b"604754", &[1; 16], &verifier), Ok(true));
        assert_eq!(verify(b"604755", &[1; 16], &verifier), Ok(false));
        assert_eq!(verify(b"604754", &[2; 16], &verifier), Ok(false));
        assert_eq!(
            verify(b"word34", &[1; 16], &verifier),
            Err(AccountError::Format)
        );
    }
}
