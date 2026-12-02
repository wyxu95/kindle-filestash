use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Error(u32);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "getrandom error {}", self.0)
    }
}

impl std::error::Error for Error {}

impl From<Error> for std::io::Error {
    fn from(e: Error) -> Self {
        std::io::Error::other(e.to_string())
    }
}

#[cfg(target_arch = "wasm32")]
#[link(wasm_import_module = "env")]
unsafe extern "C" {
    fn js_fill_random(ptr: *mut u8, len: usize);
}

#[cfg(target_arch = "wasm32")]
pub fn fill(dest: &mut [u8]) -> Result<(), Error> {
    if !dest.is_empty() {
        unsafe { js_fill_random(dest.as_mut_ptr(), dest.len()) };
    }
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
pub fn fill(dest: &mut [u8]) -> Result<(), Error> {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    let mut state = RandomState::new().build_hasher().finish();
    for chunk in dest.chunks_mut(8) {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        let b = state.to_le_bytes();
        chunk.copy_from_slice(&b[..chunk.len()]);
    }
    Ok(())
}

pub fn u32() -> Result<u32, Error> {
    let mut buf = [0u8; 4];
    fill(&mut buf)?;
    Ok(u32::from_ne_bytes(buf))
}

pub fn u64() -> Result<u64, Error> {
    let mut buf = [0u8; 8];
    fill(&mut buf)?;
    Ok(u64::from_ne_bytes(buf))
}
