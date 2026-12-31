use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::sync::Mutex;

pub(crate) const LIMIT: usize = 8 * 1024;
pub(crate) const NAME: &str = "bleed-card.svg";

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Base {
    pub hash: String,
    pub revision: u32,
}

#[derive(Clone, Serialize)]
pub(crate) struct Snapshot {
    pub text: String,
    pub base: Base,
}

pub(crate) struct Scratch(Mutex<Snapshot>);

pub(crate) fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

impl Default for Scratch {
    fn default() -> Self {
        let text = String::from("<!-- Rednow synthetic scratch -->\n");
        let base = Base {
            hash: hash(text.as_bytes()),
            revision: 0,
        };
        Self(Mutex::new(Snapshot { text, base }))
    }
}

impl Scratch {
    pub fn snapshot(&self) -> Result<Snapshot, String> {
        Ok(self.0.lock().map_err(|_| "Scratch is unavailable")?.clone())
    }

    pub fn compare_and_apply(&self, expected: &Base, text: String) -> Result<Snapshot, String> {
        if text.len() > LIMIT {
            return Err("Scratch text exceeds 8 KiB".into());
        }
        let mut current = self.0.lock().map_err(|_| "Scratch is unavailable")?;
        if current.base != *expected {
            return Err("Scratch changed after review. Refresh and review again.".into());
        }
        let revision = current
            .base
            .revision
            .checked_add(1)
            .ok_or("Scratch revision exhausted")?;
        *current = Snapshot {
            base: Base {
                hash: hash(text.as_bytes()),
                revision,
            },
            text,
        };
        Ok(current.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Barrier;

    #[test]
    fn only_one_writer_can_apply_a_reviewed_base() {
        let scratch = Scratch::default();
        let original = scratch.snapshot().unwrap().base;
        let barrier = Barrier::new(2);
        let winners = std::thread::scope(|scope| {
            let writes = ["user edit", "approved import"].map(|text| {
                scope.spawn(|| {
                    barrier.wait();
                    scratch.compare_and_apply(&original, text.into())
                })
            });
            writes.map(|write| write.join().unwrap())
        });
        let [winner] = winners
            .into_iter()
            .filter_map(Result::ok)
            .collect::<Vec<_>>()
            .try_into()
            .unwrap_or_else(|_: Vec<Snapshot>| panic!("exactly one writer should win"));
        assert_eq!(scratch.snapshot().unwrap().text, winner.text);
    }

    #[test]
    fn each_base_requires_hash_and_generation_even_after_aba() {
        let scratch = Scratch::default();
        let original = scratch.snapshot().unwrap();
        let next = scratch
            .compare_and_apply(&original.base, "changed".into())
            .unwrap();
        let restored = scratch
            .compare_and_apply(&next.base, original.text)
            .unwrap();
        assert_eq!(original.base.hash, restored.base.hash);
        assert!(
            scratch
                .compare_and_apply(&original.base, "stale".into())
                .is_err()
        );
        let mut forged = restored.base.clone();
        forged.hash = next.base.hash;
        assert!(
            scratch
                .compare_and_apply(&forged, "wrong hash".into())
                .is_err()
        );
    }
}
