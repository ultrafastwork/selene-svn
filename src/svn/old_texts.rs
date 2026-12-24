//! The committed texts that were read last, kept in memory. Reading one starts a
//! process, which takes most of the time a diff needs.

use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
};

use super::stamp::Stamp;

/// How much text is kept, in bytes. A larger text is never kept.
const MAX_BYTES: usize = 4 * 1024 * 1024;
/// How many texts are kept.
const MAX_TEXTS: usize = 64;

struct Kept {
    file: PathBuf,
    /// From before the text was read: a change in between then makes the text outdated,
    /// and never the reverse.
    stamp: Stamp,
    text: Arc<[u8]>,
}

/// The texts, the one used last at the end.
#[derive(Default)]
pub struct OldTexts(Mutex<Vec<Kept>>);

impl OldTexts {
    /// The text of `file`, if it was read when the database was as it is now.
    pub fn get(&self, file: &Path, stamp: &Stamp) -> Option<Arc<[u8]>> {
        let mut kept = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        // The others of this working copy are outdated as well.
        kept.retain(|k| !k.stamp.same_copy(stamp) || k.stamp == *stamp);
        let at = kept.iter().position(|k| k.file == file)?;
        let found = kept.remove(at);
        let text = found.text.clone();
        kept.push(found);
        Some(text)
    }

    pub fn keep(&self, file: PathBuf, stamp: Stamp, text: &[u8]) {
        if text.len() > MAX_BYTES {
            return;
        }
        let mut kept = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        kept.retain(|k| k.file != file);
        let mut size = text.len() + kept.iter().map(|k| k.text.len()).sum::<usize>();
        while size > MAX_BYTES || kept.len() >= MAX_TEXTS {
            size -= kept.remove(0).text.len();
        }
        kept.push(Kept {
            file,
            stamp,
            text: text.into(),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::svn::stamp::tests::stamp;

    #[test]
    fn a_text_is_gone_once_the_database_changed() {
        let texts = OldTexts::default();
        texts.keep("a".into(), stamp(1), b"old");
        assert_eq!(texts.get(Path::new("a"), &stamp(1)).unwrap()[..], *b"old");
        assert!(texts.get(Path::new("b"), &stamp(1)).is_none());
        assert!(texts.get(Path::new("a"), &stamp(2)).is_none());
        // Not even when the database looks as it did before.
        assert!(texts.get(Path::new("a"), &stamp(1)).is_none());
    }

    #[test]
    fn the_texts_used_longest_ago_make_room() {
        let texts = OldTexts::default();
        let half = vec![0; MAX_BYTES / 2];
        texts.keep("a".into(), stamp(1), &half);
        texts.keep("b".into(), stamp(1), &half);
        assert!(texts.get(Path::new("a"), &stamp(1)).is_some());
        texts.keep("c".into(), stamp(1), b"c");
        assert!(texts.get(Path::new("b"), &stamp(1)).is_none());
        assert!(texts.get(Path::new("a"), &stamp(1)).is_some());

        // One that is too large pushes nothing out.
        texts.keep("d".into(), stamp(1), &vec![0; MAX_BYTES + 1]);
        assert!(texts.get(Path::new("d"), &stamp(1)).is_none());
        assert!(texts.get(Path::new("c"), &stamp(1)).is_some());

        for at in 0..MAX_TEXTS {
            texts.keep(format!("{at}").into(), stamp(1), b"");
        }
        assert!(texts.get(Path::new("c"), &stamp(1)).is_none());
        assert!(texts.get(Path::new("0"), &stamp(1)).is_some());
    }
}
