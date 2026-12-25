//! A password in memory.

use std::{
    fmt,
    sync::atomic::{Ordering, compiler_fence},
};

/// Text that is overwritten when it is dropped, and never shows in a message.
pub struct Secret(Vec<u8>);

impl Secret {
    /// Takes over the memory of `text`, so no copy of it stays.
    pub fn new(text: String) -> Secret {
        Secret(text.into_bytes())
    }

    pub(super) fn bytes(&self) -> &[u8] {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl Drop for Secret {
    fn drop(&mut self) {
        wipe(&mut self.0);
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret")
    }
}

/// Overwrites all the memory of `bytes`, also what is past its end.
pub(super) fn wipe(bytes: &mut Vec<u8>) {
    let start = bytes.as_mut_ptr();
    for at in 0..bytes.capacity() {
        // SAFETY: the memory up to the capacity belongs to `bytes`. The write is volatile,
        // so it is not left out although nobody reads it.
        unsafe { start.add(at).write_volatile(0) };
    }
    compiler_fence(Ordering::SeqCst);
    bytes.clear();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_never_shows() {
        let secret = Secret::new("hunter2".to_owned());
        assert_eq!(secret.bytes(), b"hunter2");
        assert!(!format!("{secret:?}").contains("hunter2"));
    }

    #[test]
    fn wiping_leaves_only_zeros() {
        let mut bytes = b"hunter2".to_vec();
        bytes.truncate(3);
        wipe(&mut bytes);
        // SAFETY: `wipe` wrote all of the capacity.
        unsafe { bytes.set_len(bytes.capacity()) };
        assert!(bytes.iter().all(|b| *b == 0));
    }
}
