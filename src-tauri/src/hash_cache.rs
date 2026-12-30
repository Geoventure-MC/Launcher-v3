//! Mémoire des empreintes : un fichier dont le chemin, la taille et la date de modification n'ont pas
//! changé n'est pas relu au lancement suivant.
//!
//! Chaque fichier est tout de même relu au moins une fois par semaine. « Réparer » n'utilise pas
//! cette mémoire et l'efface. Un fichier de cache illisible est ignoré.
//!
//! Limite connue : un fichier modifié en gardant la même taille et la même date passe inaperçu
//! jusqu'à la relecture hebdomadaire.

use serde::{Deserialize, Serialize};
use sha1::Sha1;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const FILE_NAME: &str = "empreintes.json";
/// Au-delà, le fichier est relu même si rien n'a l'air d'avoir changé.
pub const MAX_AGE: Duration = Duration::from_secs(7 * 24 * 3600);
const VERSION: u32 = 1;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Hashes {
    pub sha1: Option<String>,
    pub sha256: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Entry {
    size: u64,
    /// Date de modification du fichier (secondes, nanosecondes).
    mtime: (u64, u32),
    /// Dernière lecture complète (secondes).
    checked: u64,
    #[serde(default)]
    sha1: Option<String>,
    #[serde(default)]
    sha256: Option<String>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Stored {
    version: u32,
    files: HashMap<String, Entry>,
}

#[derive(Debug)]
pub struct HashCache {
    path: PathBuf,
    state: Mutex<(HashMap<String, Entry>, bool)>,
    reads: AtomicUsize,
}

/// Nombre de fils de hachage : 2 à 4, pour ménager les disques durs.
pub fn threads() -> usize {
    std::thread::available_parallelism().map_or(2, |n| n.get()).clamp(2, 4)
}

/// Lit le fichier une seule fois et calcule les empreintes demandées.
pub fn hash_file(path: &Path, want_sha1: bool, want_sha256: bool) -> std::io::Result<Hashes> {
    let mut file = std::fs::File::open(path)?;
    let mut sha1 = want_sha1.then(Sha1::new);
    let mut sha256 = want_sha256.then(Sha256::new);
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        if let Some(h) = sha1.as_mut() {
            h.update(&buf[..n]);
        }
        if let Some(h) = sha256.as_mut() {
            h.update(&buf[..n]);
        }
    }
    Ok(Hashes {
        sha1: sha1.map(|h| hex::encode(h.finalize())),
        sha256: sha256.map(|h| hex::encode(h.finalize())),
    })
}

fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Taille et date précise ; `None` si le système ne donne pas la date.
fn stamp(path: &Path) -> Option<(u64, (u64, u32))> {
    let meta = std::fs::metadata(path).ok()?;
    let mtime = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    Some((meta.len(), (mtime.as_secs(), mtime.subsec_nanos())))
}

/// Lecture assez récente (une date dans le futur, horloge reculée, ne compte pas).
fn fresh(entry: &Entry, now: u64) -> bool {
    now.checked_sub(entry.checked).is_some_and(|age| age < MAX_AGE.as_secs())
}

impl HashCache {
    pub fn load(dir: &Path) -> Self {
        let path = dir.join(FILE_NAME);
        let files = std::fs::read(&path)
            .ok()
            .and_then(|b| serde_json::from_slice::<Stored>(&b).ok())
            .filter(|s| s.version == VERSION)
            .map(|s| s.files)
            .unwrap_or_default();
        Self { path, state: Mutex::new((files, false)), reads: AtomicUsize::new(0) }
    }

    /// Efface la mémoire : tout sera relu au prochain lancement.
    pub fn clear(dir: &Path) {
        let _ = std::fs::remove_file(dir.join(FILE_NAME));
    }

    fn lock(&self) -> MutexGuard<'_, (HashMap<String, Entry>, bool)> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Nombre de fichiers réellement lus depuis le chargement.
    pub fn reads(&self) -> usize {
        self.reads.load(Ordering::SeqCst)
    }

    /// Empreintes du fichier, tirées de la mémoire s'il n'a pas changé. Bloquant.
    pub fn hashes(&self, path: &Path, want_sha1: bool, want_sha256: bool) -> std::io::Result<Hashes> {
        let key = path.to_string_lossy().into_owned();
        let before = stamp(path);
        if let Some((size, mtime)) = before {
            if let Some(e) = self.lock().0.get(&key) {
                if e.size == size
                    && e.mtime == mtime
                    && fresh(e, now_secs())
                    && (!want_sha1 || e.sha1.is_some())
                    && (!want_sha256 || e.sha256.is_some())
                {
                    return Ok(Hashes { sha1: e.sha1.clone(), sha256: e.sha256.clone() });
                }
            }
        }
        let hashes = hash_file(path, want_sha1, want_sha256)?;
        self.reads.fetch_add(1, Ordering::SeqCst);
        // Rien n'est retenu si le fichier a changé pendant la lecture.
        if let Some((size, mtime)) = before.filter(|b| stamp(path) == Some(*b)) {
            let mut state = self.lock();
            state.0.insert(
                key,
                Entry { size, mtime, checked: now_secs(), sha1: hashes.sha1.clone(), sha256: hashes.sha256.clone() },
            );
            state.1 = true;
        }
        Ok(hashes)
    }

    /// Écrit la mémoire sur le disque (fichier temporaire puis renommage).
    pub fn save(&self) -> std::io::Result<()> {
        let mut state = self.lock();
        if !state.1 {
            return Ok(());
        }
        let now = now_secs();
        state.0.retain(|_, e| fresh(e, now));
        let bytes = serde_json::to_vec(&Stored { version: VERSION, files: state.0.clone() })?;
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let tmp = self.path.with_extension(format!("tmp{}", std::process::id()));
        let written = std::fs::File::create(&tmp)
            .and_then(|mut f| f.write_all(&bytes).and_then(|()| f.sync_all()))
            .and_then(|()| std::fs::rename(&tmp, &self.path));
        match written {
            Ok(()) => state.1 = false,
            Err(_) => {
                let _ = std::fs::remove_file(&tmp);
            }
        }
        written
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set_mtime(path: &Path, time: SystemTime) {
        std::fs::File::options().write(true).open(path).unwrap().set_modified(time).unwrap();
    }

    fn sha1_of(bytes: &[u8]) -> Option<String> {
        Some(hex::encode(Sha1::digest(bytes)))
    }

    #[test]
    fn unchanged_file_is_not_read_again() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("a.jar");
        std::fs::write(&file, b"contenu").unwrap();
        let cache = HashCache::load(tmp.path());
        assert_eq!(cache.hashes(&file, true, false).unwrap().sha1, sha1_of(b"contenu"));
        cache.save().unwrap();

        let again = HashCache::load(tmp.path());
        assert_eq!(again.hashes(&file, true, false).unwrap().sha1, sha1_of(b"contenu"));
        assert_eq!(again.reads(), 0);
    }

    #[test]
    fn size_date_or_algorithm_change_forces_a_read() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("a.jar");
        std::fs::write(&file, b"contenu").unwrap();
        let t = SystemTime::now() - Duration::from_secs(3600);
        set_mtime(&file, t);
        let cache = HashCache::load(tmp.path());
        cache.hashes(&file, true, false).unwrap();

        // Même taille, date différente d'une milliseconde.
        std::fs::write(&file, b"CONTENU").unwrap();
        set_mtime(&file, t + Duration::from_millis(1));
        assert_eq!(cache.hashes(&file, true, false).unwrap().sha1, sha1_of(b"CONTENU"));
        // Même date, taille différente.
        std::fs::write(&file, b"CONTENU long").unwrap();
        set_mtime(&file, t + Duration::from_millis(1));
        assert_eq!(cache.hashes(&file, true, false).unwrap().sha1, sha1_of(b"CONTENU long"));
        // Empreinte jamais calculée.
        assert!(cache.hashes(&file, true, true).unwrap().sha256.is_some());
        assert_eq!(cache.reads(), 4);

        std::fs::remove_file(&file).unwrap();
        assert!(cache.hashes(&file, true, false).is_err());
    }

    #[test]
    fn old_or_future_checks_are_read_again() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("a.jar");
        std::fs::write(&file, b"contenu").unwrap();
        let cache = HashCache::load(tmp.path());
        cache.hashes(&file, true, false).unwrap();
        for checked in [now_secs() - MAX_AGE.as_secs() - 1, now_secs() + 3600] {
            cache.lock().0.values_mut().for_each(|e| e.checked = checked);
            let before = cache.reads();
            cache.hashes(&file, true, false).unwrap();
            assert_eq!(cache.reads(), before + 1);
        }
    }

    #[test]
    fn unreadable_cache_is_ignored_and_replaced() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("a.jar");
        std::fs::write(&file, b"contenu").unwrap();
        for garbage in [&b"{pas du json"[..], br#"{"version":99,"files":{}}"#, b""] {
            std::fs::write(tmp.path().join(FILE_NAME), garbage).unwrap();
            let cache = HashCache::load(tmp.path());
            assert_eq!(cache.hashes(&file, true, false).unwrap().sha1, sha1_of(b"contenu"));
            assert_eq!(cache.reads(), 1);
            cache.save().unwrap();
            assert_eq!(HashCache::load(tmp.path()).lock().0.len(), 1);
        }
        let leftovers = std::fs::read_dir(tmp.path()).unwrap().count();
        assert_eq!(leftovers, 2, "le fichier temporaire ne doit pas rester");
        HashCache::clear(tmp.path());
        assert!(!tmp.path().join(FILE_NAME).exists());
    }

    #[test]
    fn thread_count_stays_between_two_and_four() {
        assert!((2..=4).contains(&threads()));
    }
}
