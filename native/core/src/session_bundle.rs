//! Encryption used by the JSON handoff and the ZIP manifest.
use ring::{
    aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM},
    pbkdf2::{derive, PBKDF2_HMAC_SHA256},
};
use std::num::NonZeroU32;

pub fn derive_key(password: &[u8], salt: &[u8]) -> [u8; 32] {
    let mut key = [0; 32];
    derive(
        PBKDF2_HMAC_SHA256,
        NonZeroU32::new(200_000).unwrap(),
        salt,
        password,
        &mut key,
    );
    key
}

fn cipher(password: &[u8], salt: &[u8]) -> LessSafeKey {
    let key = derive_key(password, salt);
    LessSafeKey::new(UnboundKey::new(&AES_256_GCM, &key).expect("AES-256 uses a 32-byte key"))
}

/// The last 16 bytes are the GCM tag, stored separately in the JSON format.
pub fn seal(
    password: &[u8],
    salt: &[u8],
    iv: [u8; 12],
    mut data: Vec<u8>,
) -> Result<Vec<u8>, &'static str> {
    cipher(password, salt)
        .seal_in_place_append_tag(Nonce::assume_unique_for_key(iv), Aad::empty(), &mut data)
        .map_err(|_| "bundle encryption failed")?;
    Ok(data)
}

pub fn open(
    password: &[u8],
    salt: &[u8],
    iv: [u8; 12],
    mut ciphertext: Vec<u8>,
    tag: [u8; 16],
) -> Result<Vec<u8>, &'static str> {
    ciphertext.extend_from_slice(&tag);
    let len = cipher(password, salt)
        .open_in_place(
            Nonce::assume_unique_for_key(iv),
            Aad::empty(),
            &mut ciphertext,
        )
        .map_err(|_| "Unsupported state or unable to authenticate data")?
        .len();
    ciphertext.truncate(len);
    Ok(ciphertext)
}
