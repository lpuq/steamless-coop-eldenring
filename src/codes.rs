//! Room codes. Same format and derivation as R4/R5, so existing codes keep working.
use anyhow::{Result, anyhow, bail};
use iroh::SecretKey;
use rand::Rng;
use sha2::{Digest, Sha256};

/// About 99 bits, without look-alike characters.
pub fn generate() -> String {
    const LETTERS: &[u8] = b"abcdefghjkmnpqrstuvwxyz23456789";
    let mut rng = rand::rng();
    let mut part = || -> String {
        (0..5).map(|_| LETTERS[rng.random_range(0..LETTERS.len())] as char).collect()
    };
    [part(), part(), part(), part()].join("-")
}

pub fn check(text: &str) -> Result<String> {
    let code: String = text.split_whitespace().collect();
    if ["SC1-", "SC2T-", "SC2P-"].iter().any(|p| code.starts_with(p)) {
        bail!("That is an old one-time invite. Ask your friend for the code shown in their R6 launcher.");
    }
    if !(12..=64).contains(&code.len())
        || !code.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    {
        bail!("That doesn't look like a complete code. Ask your friend to press Copy and send it again.");
    }
    Ok(code)
}

/// The room a code leads to: the owner's network identity and the shared secret.
#[derive(Clone)]
pub struct Keys {
    pub secret: SecretKey,
    pub token: [u8; 16],
}

impl Keys {
    pub fn derive(code: &str) -> Result<Self> {
        let params = scrypt::Params::new(15, 8, 1, 48).map_err(|e| anyhow!("{e}"))?;
        let mut out = [0u8; 48];
        scrypt::scrypt(code.as_bytes(), b"steamless-coop-room-v1", &params, &mut out).map_err(|e| anyhow!("{e}"))?;
        Ok(Self {
            secret: SecretKey::from_bytes(out[..32].try_into()?),
            token: out[32..].try_into()?,
        })
    }
}

/// Seamless Co-op's own password, identical for everyone in a room.
pub fn game_password(token: &[u8; 16]) -> String {
    let mut h = Sha256::new();
    h.update(b"steamless-game-v1");
    h.update(token);
    hex::encode(h.finalize())[..16].to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_r5() {
        // Computed with R5's party.room_keys and hashing.
        let keys = Keys::derive("abcde-fghjk-mnpqr-stuvw").unwrap();
        assert_eq!(hex::encode(keys.secret.to_bytes()), include_str!("../tests/r5_seed.txt").trim());
        assert_eq!(game_password(&keys.token), include_str!("../tests/r5_password.txt").trim());
    }

    #[test]
    fn validation() {
        assert_eq!(check(" abcde-fghjk-\nmnpqr-stuvw ").unwrap(), "abcde-fghjk-mnpqr-stuvw");
        for bad in ["", "short", "SC2P-aaaaaaaaaaaaaaaaaa", "has/slash/in/the/code"] {
            assert!(check(bad).is_err());
        }
        assert!(check(&generate()).is_ok());
        assert_ne!(generate(), generate());
    }
}
