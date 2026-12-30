use crate::error::{LauncherError, LauncherResult};
use crate::hash_cache::{self, HashCache};
use futures_util::{StreamExt, TryStreamExt};
use serde::{Deserialize, Serialize};
use sha1::Sha1;
use sha2::{Digest, Sha256};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use url::Url;

pub const DEFAULT_CONCURRENCY: usize = 12;
pub const MAX_RETRIES: usize = 2;
/// La progression est envoyée à l'interface 4 fois par seconde au plus.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(250);

/// Entrée d'un fichier dans le manifeste du modpack (`launcher.geoventure.fr/data/`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ManifestEntry {
    pub path: String,
    pub url: String,
    #[serde(default)]
    pub size: Option<u64>,
    /// Hash SHA-1 hexadécimal (historique Azuriom / CentralCorp).
    #[serde(default)]
    pub hash: Option<String>,
    /// Hash SHA-256 hexadécimal optionnel (vérification renforcée).
    #[serde(default)]
    pub sha256: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiffScanReport {
    pub total: usize,
    pub valid: Vec<ManifestEntry>,
    pub missing: Vec<ManifestEntry>,
    pub corrupted: Vec<ManifestEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DownloadProgress {
    pub completed: usize,
    pub total: usize,
    pub current_file: String,
    /// Octets reçus du réseau (sans la partie déjà sur le disque d'un fichier repris).
    pub downloaded_bytes: u64,
    /// Octets restant à recevoir ; `None` si le manifeste ne donne pas toutes les tailles.
    pub remaining_bytes: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileSyncError {
    pub path: String,
    pub error: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncReport {
    pub total: usize,
    pub valid_count: usize,
    pub downloaded_count: usize,
    pub failed: Vec<FileSyncError>,
}

/// Résout un chemin relatif de manifeste à l'intérieur de `base_dir` en bloquant toute traversée (`..`, absolu, UNC).
pub fn resolve_safe_path(base_dir: &Path, relative: &str) -> LauncherResult<PathBuf> {
    let trimmed = relative.trim();
    if trimmed.is_empty()
        || trimmed.contains('\0')
        || trimmed.contains('\r')
        || trimmed.contains('\n')
        || trimmed.starts_with('/')
        || trimmed.starts_with('\\')
    {
        return Err(LauncherError::UnsafePath(relative.to_string()));
    }

    let normalized = trimmed.replace('\\', "/");
    let rel_path = Path::new(&normalized);
    let mut out = base_dir.to_path_buf();

    for comp in rel_path.components() {
        match comp {
            Component::Normal(part) => {
                let s = part.to_string_lossy();
                if s.contains(':') {
                    return Err(LauncherError::UnsafePath(relative.to_string()));
                }
                out.push(part);
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(LauncherError::UnsafePath(relative.to_string()));
            }
        }
    }

    if out == base_dir {
        return Err(LauncherError::UnsafePath(relative.to_string()));
    }

    Ok(out)
}

pub fn is_safe_http_url(raw: &str) -> bool {
    Url::parse(raw)
        .map(|u| {
            u.scheme() == "https"
                || (u.scheme() == "http"
                    && matches!(u.host_str(), Some("localhost" | "127.0.0.1" | "[::1]")))
        })
        .unwrap_or(false)
}

pub fn is_ignored_path(rel_path: &str, ignored: &[String]) -> bool {
    let norm = rel_path.replace('\\', "/");
    let norm = norm.trim_start_matches("./");
    ignored.iter().any(|pattern| {
        let p = pattern.replace('\\', "/");
        let p = p.trim_matches('/');
        if p.is_empty() {
            return false;
        }
        norm == p || norm.starts_with(&format!("{p}/"))
    })
}

/// Niveau de contrôle d'un fichier déjà présent sur le disque.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VerifyMode {
    /// Taille + empreintes (modpack, Java, librairies).
    Full,
    /// Taille seule : pour les ressources du jeu, rangées sous leur propre empreinte
    /// (`assets/objects/ab/abcdef…`) et trop nombreuses pour être relues à chaque lancement.
    SizeOnly,
}

/// Vérifie la taille, le SHA-256 (si présent) et le SHA-1 (si présent) d'un fichier local.
pub async fn verify_local_file(entry: &ManifestEntry, target: &Path) -> LauncherResult<bool> {
    verify_local_file_with(entry, target, VerifyMode::Full).await
}

pub async fn verify_local_file_with(
    entry: &ManifestEntry,
    target: &Path,
    mode: VerifyMode,
) -> LauncherResult<bool> {
    verify_cached(entry, target, mode, None).await
}

/// Comme `verify_local_file_with`, sans relire un fichier inchangé déjà connu de `cache`.
async fn verify_cached(
    entry: &ManifestEntry,
    target: &Path,
    mode: VerifyMode,
    cache: Option<Arc<HashCache>>,
) -> LauncherResult<bool> {
    let meta = match tokio::fs::metadata(target).await {
        Ok(m) if m.is_file() => m,
        _ => return Ok(false),
    };

    if let Some(expected_size) = entry.size {
        if meta.len() != expected_size {
            return Ok(false);
        }
    }

    if mode == VerifyMode::SizeOnly && entry.size.is_some() {
        return Ok(true);
    }

    let want_sha1 = expected(&entry.hash).is_some();
    let want_sha256 = expected(&entry.sha256).is_some();
    if !want_sha1 && !want_sha256 {
        return Ok(true);
    }

    let path = target.to_path_buf();
    let actual = tokio::task::spawn_blocking(move || match cache {
        Some(c) => c.hashes(&path, want_sha1, want_sha256),
        None => hash_cache::hash_file(&path, want_sha1, want_sha256),
    })
    .await
    .map_err(|e| LauncherError::Internal(e.to_string()))??;

    let matches = |wanted: &Option<String>, got: &Option<String>| {
        expected(wanted).map_or(true, |w| got.as_deref().is_some_and(|g| g.eq_ignore_ascii_case(w)))
    };
    Ok(matches(&entry.sha256, &actual.sha256) && matches(&entry.hash, &actual.sha1))
}

/// Empreinte attendue, si le manifeste en donne une.
fn expected(hash: &Option<String>) -> Option<&str> {
    hash.as_deref().filter(|s| !s.is_empty())
}

/// Compare le manifeste aux fichiers sur disque sans rien modifier (scan différentiel).
pub async fn diff_verify_manifest(
    manifest: &[ManifestEntry],
    game_dir: &Path,
    ignored: &[String],
) -> LauncherResult<DiffScanReport> {
    diff_verify_with(manifest, game_dir, &SyncOptions::modpack(ignored.to_vec())).await
}

/// Règles de synchronisation d'un lot de fichiers.
#[derive(Debug, Clone)]
pub struct SyncOptions {
    pub ignored: Vec<String>,
    pub verify: VerifyMode,
    /// Protège les réglages du joueur (options.txt, config/… déjà présents) et les mods
    /// désactivés (`<mod>.jar-disable`) : jamais remplacés par une mise à jour du modpack.
    pub protect_user_files: bool,
    pub concurrency: usize,
    /// Mémoire des empreintes ; `None` = tout est relu.
    pub cache: Option<Arc<HashCache>>,
}

impl SyncOptions {
    pub fn modpack(ignored: Vec<String>) -> Self {
        Self {
            ignored,
            verify: VerifyMode::Full,
            protect_user_files: true,
            concurrency: DEFAULT_CONCURRENCY,
            cache: None,
        }
    }

    pub fn game_files(verify: VerifyMode) -> Self {
        Self {
            ignored: Vec::new(),
            verify,
            protect_user_files: false,
            concurrency: 16,
            cache: None,
        }
    }
}

/// Réglages du joueur (même liste que `utils/userdata.js` du launcher Electron).
pub const USER_FILES: &[&str] = &[
    "options.txt",
    "optionsof.txt",
    "optionsshaders.txt",
    "servers.dat",
    "servers.dat_old",
    "usercache.json",
    "realms_persistence.json",
    "hotbar.nbt",
];
pub const USER_DIRS: &[&str] = &[
    "saves",
    "screenshots",
    "resourcepacks",
    "shaderpacks",
    "logs",
    "crash-reports",
    "schematics",
    "journeymap",
    "xaero",
    "XaeroWorldMap",
    "XaeroWaypoints",
    "backups",
    "replay_recordings",
    "instances",
];

/// Ce chemin du modpack appartient-il au joueur (jamais remplacé s'il existe déjà) ?
pub fn is_user_path(rel: &str) -> bool {
    let p = rel.replace('\\', "/");
    let p = p.trim_start_matches('/');
    if USER_FILES.contains(&p) || p.starts_with("config/") {
        return true;
    }
    USER_DIRS
        .iter()
        .any(|d| p == *d || p.starts_with(&format!("{d}/")))
}

fn disabled_variant(target: &Path) -> PathBuf {
    let mut s = target.as_os_str().to_os_string();
    s.push("-disable");
    PathBuf::from(s)
}

enum FileState {
    Valid,
    Missing,
    Corrupted,
}

async fn file_state(
    entry: &ManifestEntry,
    target: &Path,
    protect_user_files: bool,
    mode: VerifyMode,
    cache: Option<Arc<HashCache>>,
) -> LauncherResult<FileState> {
    if protect_user_files {
        let exists = tokio::fs::try_exists(target).await.unwrap_or(false);
        if (exists && is_user_path(&entry.path))
            || tokio::fs::try_exists(disabled_variant(target)).await.unwrap_or(false)
        {
            return Ok(FileState::Valid);
        }
    }
    match tokio::fs::metadata(target).await {
        Ok(meta) if meta.is_file() => Ok(if verify_cached(entry, target, mode, cache).await? {
            FileState::Valid
        } else {
            FileState::Corrupted
        }),
        _ => Ok(FileState::Missing),
    }
}

pub async fn diff_verify_with(
    manifest: &[ManifestEntry],
    game_dir: &Path,
    opts: &SyncOptions,
) -> LauncherResult<DiffScanReport> {
    let mut checks = Vec::new();
    for entry in manifest {
        if is_ignored_path(&entry.path, &opts.ignored) {
            continue;
        }
        let target = resolve_safe_path(game_dir, &entry.path)?;
        checks.push((entry.clone(), target));
    }

    let (protect, mode) = (opts.protect_user_files, opts.verify);
    // `buffered` : quelques fichiers hachés en même temps, résultats dans l'ordre du manifeste.
    let states: Vec<(ManifestEntry, FileState)> = futures_util::stream::iter(checks.into_iter().map(
        |(entry, target)| {
            let cache = opts.cache.clone();
            async move {
                let state = file_state(&entry, &target, protect, mode, cache).await?;
                Ok::<_, LauncherError>((entry, state))
            }
        },
    ))
    .buffered(hash_cache::threads())
    .try_collect()
    .await?;

    let mut valid = Vec::new();
    let mut missing = Vec::new();
    let mut corrupted = Vec::new();
    for (entry, state) in states {
        match state {
            FileState::Valid => valid.push(entry),
            FileState::Missing => missing.push(entry),
            FileState::Corrupted => corrupted.push(entry),
        }
    }

    let total = valid.len() + missing.len() + corrupted.len();
    Ok(DiffScanReport {
        total,
        valid,
        missing,
        corrupted,
    })
}

/// Compteurs communs aux téléchargements en cours, pour la vitesse et le temps restant.
#[derive(Debug, Default)]
struct Meter {
    /// Octets reçus du réseau.
    received: AtomicU64,
    /// Octets des fichiers à télécharger déjà sur le disque (repris compris).
    present: AtomicU64,
}

/// Télécharge un fichier dans `<cible>.part`, vérifie son empreinte puis le met en place.
///
/// Après une coupure, le `.part` est gardé et complété à l'essai suivant (ou au prochain
/// lancement). Une empreinte fausse l'efface : le fichier est repris une fois depuis le début.
async fn download_and_verify_one(
    client: &reqwest::Client,
    entry: &ManifestEntry,
    target: &Path,
    meter: &Meter,
) -> LauncherResult<()> {
    if !is_safe_http_url(&entry.url) {
        return Err(LauncherError::InvalidUrl(entry.url.clone()));
    }

    if let Some(parent) = target.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }

    let part_path = part_path_of(target);
    let mut counted = 0u64;
    let mut retries = 0usize;
    let mut bad_checksum = false;

    loop {
        match stream_to_part_and_verify(client, entry, &part_path, meter, &mut counted).await {
            Ok(()) => {
                if tokio::fs::try_exists(target).await.unwrap_or(false) {
                    let _ = tokio::fs::remove_file(target).await;
                }
                tokio::fs::rename(&part_path, target).await?;
                return Ok(());
            }
            Err(err @ LauncherError::ChecksumMismatch { .. }) => {
                let _ = tokio::fs::remove_file(&part_path).await;
                if bad_checksum {
                    return Err(err);
                }
                bad_checksum = true;
            }
            Err(err) => {
                if retries >= MAX_RETRIES {
                    return Err(err);
                }
                retries += 1;
                tokio::time::sleep(Duration::from_millis(250 * retries as u64)).await;
            }
        }
    }
}

fn part_path_of(target: &Path) -> PathBuf {
    target.with_extension(format!(
        "{}part",
        target
            .extension()
            .map(|e| format!("{}.", e.to_string_lossy()))
            .unwrap_or_default()
    ))
}

/// Demande le fichier, à partir de l'octet `offset` s'il n'est pas nul.
async fn request(
    client: &reqwest::Client,
    entry: &ManifestEntry,
    offset: u64,
) -> LauncherResult<reqwest::Response> {
    let mut req = client.get(&entry.url);
    if offset > 0 {
        req = req.header(reqwest::header::RANGE, format!("bytes={offset}-"));
    }
    req.send().await.map_err(|e| {
        if e.is_timeout() {
            LauncherError::Timeout(entry.url.clone())
        } else {
            LauncherError::Network {
                url: entry.url.clone(),
                message: e.to_string(),
            }
        }
    })
}

/// `Content-Range: bytes <offset>-…/<total>` : la réponse commence bien là où le `.part` s'arrête,
/// et le fichier du serveur a la taille attendue (quand les deux sont connues).
fn resumes_at(headers: &reqwest::header::HeaderMap, offset: u64, size: Option<u64>) -> bool {
    let Some((range, total)) = headers
        .get(reqwest::header::CONTENT_RANGE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().strip_prefix("bytes "))
        .and_then(|v| v.split_once('/'))
    else {
        return false;
    };
    let start = range.split_once('-').and_then(|(s, _)| s.trim().parse::<u64>().ok());
    let total_ok = match (total.trim().parse::<u64>(), size) {
        (Ok(t), Some(s)) => t == s,
        _ => true,
    };
    start == Some(offset) && total_ok
}

async fn stream_to_part_and_verify(
    client: &reqwest::Client,
    entry: &ManifestEntry,
    part_path: &Path,
    meter: &Meter,
    counted: &mut u64,
) -> LauncherResult<()> {
    let expected_sha1 = expected(&entry.hash);
    let expected_sha256 = expected(&entry.sha256);

    // Reprise seulement si une empreinte permettra de contrôler le fichier complet.
    let resumable = expected_sha1.is_some() || expected_sha256.is_some();
    let mut offset = match tokio::fs::metadata(part_path).await {
        Ok(m) if resumable && m.is_file() && entry.size.map_or(true, |s| m.len() < s) => m.len(),
        _ => 0,
    };

    let mut resp = request(client, entry, offset).await?;
    if offset > 0 {
        match resp.status().as_u16() {
            206 if resumes_at(resp.headers(), offset, entry.size) => {}
            // Le serveur ignore la demande de reprise : il renvoie tout, on écrit depuis le début.
            200 => offset = 0,
            // Mauvaise plage : on redemande le fichier entier.
            206 | 416 => {
                offset = 0;
                resp = request(client, entry, 0).await?;
            }
            // Autre erreur (serveur en panne…) : le `.part` reste pour plus tard.
            _ => {}
        }
    }

    let status = resp.status();
    if !status.is_success() || (offset == 0 && status.as_u16() == 206) {
        return Err(LauncherError::HttpStatus {
            status: status.as_u16(),
            url: entry.url.clone(),
        });
    }

    let mut sha1_hasher = Sha1::new();
    let mut sha256_hasher = Sha256::new();
    let mut file = if offset > 0 {
        // L'empreinte porte sur le fichier entier : relire ce qui est déjà là.
        let mut part = tokio::fs::File::open(part_path).await?.take(offset);
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let n = part.read(&mut buf).await?;
            if n == 0 {
                break;
            }
            sha1_hasher.update(&buf[..n]);
            sha256_hasher.update(&buf[..n]);
        }
        tokio::fs::OpenOptions::new().append(true).open(part_path).await?
    } else {
        tokio::fs::File::create(part_path).await?
    };

    meter.present.fetch_sub(*counted, Ordering::SeqCst);
    meter.present.fetch_add(offset, Ordering::SeqCst);
    *counted = offset;

    let mut stream = resp.bytes_stream();
    while let Some(chunk_res) = stream.next().await {
        let chunk = match chunk_res {
            Ok(chunk) => chunk,
            Err(e) => {
                // Tout ce qui a été reçu doit être sur le disque avant la reprise.
                file.flush().await?;
                return Err(LauncherError::Network {
                    url: entry.url.clone(),
                    message: e.to_string(),
                });
            }
        };
        file.write_all(&chunk).await?;
        sha1_hasher.update(&chunk);
        sha256_hasher.update(&chunk);
        let n = chunk.len() as u64;
        *counted += n;
        meter.present.fetch_add(n, Ordering::SeqCst);
        meter.received.fetch_add(n, Ordering::SeqCst);
    }
    file.flush().await?;
    drop(file);

    let checks = [
        ("SHA-256", expected_sha256, hex::encode(sha256_hasher.finalize())),
        ("SHA-1", expected_sha1, hex::encode(sha1_hasher.finalize())),
    ];
    for (algorithm, wanted, actual) in checks {
        let Some(wanted) = wanted else { continue };
        if actual.eq_ignore_ascii_case(wanted) {
            continue;
        }
        // Fichier incomplet (fin de réponse prématurée) : le `.part` reste, à compléter.
        if entry.size.is_some_and(|s| *counted < s) {
            return Err(LauncherError::Network {
                url: entry.url.clone(),
                message: "transfert incomplet".into(),
            });
        }
        return Err(LauncherError::ChecksumMismatch {
            algorithm,
            path: entry.path.clone(),
            expected: wanted.to_lowercase(),
            actual,
        });
    }

    Ok(())
}

/// Synchronise les fichiers manquants ou corrompus du modpack en parallèle avec vérification SHA-1 / SHA-256.
pub async fn sync_modpack_parallel<F>(
    client: reqwest::Client,
    manifest: &[ManifestEntry],
    game_dir: &Path,
    ignored: &[String],
    concurrency: usize,
    on_progress: F,
) -> LauncherResult<SyncReport>
where
    F: Fn(DownloadProgress) + Send + Sync + 'static,
{
    let mut opts = SyncOptions::modpack(ignored.to_vec());
    opts.concurrency = concurrency;
    sync_files(client, manifest, game_dir, &opts, on_progress).await
}

/// Télécharge en parallèle les fichiers manquants ou altérés d'un lot (modpack, jeu, Java…).
pub async fn sync_files<F>(
    client: reqwest::Client,
    manifest: &[ManifestEntry],
    game_dir: &Path,
    opts: &SyncOptions,
    on_progress: F,
) -> LauncherResult<SyncReport>
where
    F: Fn(DownloadProgress) + Send + Sync + 'static,
{
    let concurrency = opts.concurrency;
    let scan = Box::pin(diff_verify_with(manifest, game_dir, opts)).await?;
    if let Some(cache) = &opts.cache {
        // Au mieux : sans ce fichier, tout sera simplement relu.
        let _ = cache.save();
    }
    let mut to_download = Vec::with_capacity(scan.missing.len() + scan.corrupted.len());
    to_download.extend(scan.missing);
    to_download.extend(scan.corrupted);

    let total_dl = to_download.len();
    if total_dl == 0 {
        return Ok(SyncReport {
            total: scan.total,
            valid_count: scan.valid.len(),
            downloaded_count: 0,
            failed: Vec::new(),
        });
    }

    let sem = Arc::new(Semaphore::new(concurrency.clamp(1, 32)));
    let meter = Arc::new(Meter::default());
    let current_file = Arc::new(Mutex::new(String::new()));
    let total_bytes: Option<u64> = to_download.iter().map(|e| e.size).sum();
    let mut join_set = JoinSet::new();

    for entry in to_download {
        let target = resolve_safe_path(game_dir, &entry.path)?;
        let sem_cloned = Arc::clone(&sem);
        let client_cloned = client.clone();
        let meter_cloned = Arc::clone(&meter);
        let current_cloned = Arc::clone(&current_file);

        join_set.spawn(async move {
            let _permit = sem_cloned
                .acquire_owned()
                .await
                .map_err(|e| LauncherError::Internal(e.to_string()))?;

            current_cloned.lock().unwrap_or_else(|e| e.into_inner()).clone_from(&entry.path);
            let res = Box::pin(download_and_verify_one(&client_cloned, &entry, &target, &meter_cloned)).await;
            Ok::<(String, LauncherResult<()>), LauncherError>((entry.path, res))
        });
    }

    let mut downloaded_count = 0usize;
    let mut failed = Vec::new();
    let mut completed = 0usize;
    let emit = |completed: usize| {
        on_progress(DownloadProgress {
            completed,
            total: total_dl,
            current_file: current_file.lock().unwrap_or_else(|e| e.into_inner()).clone(),
            downloaded_bytes: meter.received.load(Ordering::SeqCst),
            remaining_bytes: total_bytes.map(|t| t.saturating_sub(meter.present.load(Ordering::SeqCst))),
        });
    };
    let mut ticker = tokio::time::interval(PROGRESS_INTERVAL);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        let joined = tokio::select! {
            joined = join_set.join_next() => joined,
            _ = ticker.tick() => {
                emit(completed);
                continue;
            }
        };
        let Some(joined) = joined else { break };
        completed += 1;
        match joined {
            Ok(Ok((_, Ok(())))) => downloaded_count += 1,
            Ok(Ok((path, Err(err)))) => failed.push(FileSyncError {
                path,
                error: err.to_string(),
            }),
            Ok(Err(err)) => failed.push(FileSyncError {
                path: "<worker>".into(),
                error: err.to_string(),
            }),
            Err(join_err) => failed.push(FileSyncError {
                path: "<task>".into(),
                error: join_err.to_string(),
            }),
        }
    }
    emit(completed);

    Ok(SyncReport {
        total: scan.total,
        valid_count: scan.valid.len(),
        downloaded_count,
        failed,
    })
}

/// Supprime de `mods/` les anciens jars qui ne sont plus dans le modpack (sinon deux versions du
/// même mod se chargent et Forge plante). Ne touche jamais : un mod désactivé (`.jar-disable`),
/// un mod communauté installé par le joueur, un chemin de la liste `ignored`. Ne fait RIEN si le
/// manifeste est vide (panel en panne qui renverrait `[]` : on ne vide pas le dossier du joueur).
pub async fn cleanup_stale_mods(
    game_dir: &Path,
    manifest: &[ManifestEntry],
    ignored: &[String],
) -> LauncherResult<Vec<String>> {
    let mut removed = Vec::new();
    if !manifest.iter().any(|e| e.path.replace('\\', "/").starts_with("mods/")) {
        return Ok(removed);
    }
    let wanted: std::collections::HashSet<String> = manifest
        .iter()
        .map(|e| e.path.replace('\\', "/").trim_start_matches("./").to_string())
        .collect();
    let community: Vec<String> = tokio::fs::read(game_dir.join("launcher_config/community_mods.json"))
        .await
        .ok()
        .and_then(|b| serde_json::from_slice::<Vec<String>>(&b).ok())
        .unwrap_or_default();

    let mods_dir = game_dir.join("mods");
    let mut rd = match tokio::fs::read_dir(&mods_dir).await {
        Ok(rd) => rd,
        Err(_) => return Ok(removed),
    };
    while let Some(entry) = rd.next_entry().await? {
        let ft = entry.file_type().await?;
        if !ft.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        if !name.to_ascii_lowercase().ends_with(".jar") {
            continue;
        }
        let rel = format!("mods/{name}");
        if wanted.contains(&rel) || community.contains(&name) || is_ignored_path(&rel, ignored) {
            continue;
        }
        if tokio::fs::remove_file(entry.path()).await.is_ok() {
            removed.push(rel);
        }
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn resolve_safe_path_blocks_traversal_and_absolute_paths() {
        let base = Path::new("/tmp/geoventure");
        assert!(resolve_safe_path(base, "mods/create-1.20.1.jar").is_ok());
        assert!(resolve_safe_path(base, "../evil.jar").is_err());
        assert!(resolve_safe_path(base, "mods/../../evil.jar").is_err());
        assert!(resolve_safe_path(base, "/etc/passwd").is_err());
        assert!(resolve_safe_path(base, "C:\\Windows\\system32\\cmd.exe").is_err());
        assert!(resolve_safe_path(base, "").is_err());
    }

    #[tokio::test]
    async fn cleanup_removes_only_stale_mods() {
        let tmp = tempfile::tempdir().unwrap();
        let mods = tmp.path().join("mods");
        std::fs::create_dir_all(&mods).unwrap();
        std::fs::create_dir_all(tmp.path().join("launcher_config")).unwrap();
        for f in ["keep.jar", "old.jar", "mine.jar", "opt.jar-disable", "notes.txt"] {
            std::fs::write(mods.join(f), b"x").unwrap();
        }
        std::fs::write(
            tmp.path().join("launcher_config/community_mods.json"),
            br#"["mine.jar"]"#,
        )
        .unwrap();
        let entry = |p: &str| ManifestEntry {
            path: p.into(),
            url: "https://x/y".into(),
            size: None,
            hash: None,
            sha256: None,
        };
        // Manifeste vide : rien n'est supprimé.
        assert!(cleanup_stale_mods(tmp.path(), &[], &[]).await.unwrap().is_empty());
        let removed = cleanup_stale_mods(tmp.path(), &[entry("mods/keep.jar")], &[])
            .await
            .unwrap();
        assert_eq!(removed, vec!["mods/old.jar".to_string()]);
        assert!(mods.join("keep.jar").exists());
        assert!(mods.join("mine.jar").exists());
        assert!(mods.join("opt.jar-disable").exists());
    }

    #[tokio::test]
    async fn user_files_and_disabled_mods_are_never_replaced() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join("config")).unwrap();
        std::fs::create_dir_all(tmp.path().join("mods")).unwrap();
        std::fs::write(tmp.path().join("config/geo.toml"), b"perso").unwrap();
        std::fs::write(tmp.path().join("mods/map.jar-disable"), b"x").unwrap();
        let entry = |p: &str| ManifestEntry {
            path: p.into(),
            url: "https://x/y".into(),
            size: Some(999),
            hash: Some("00".into()),
            sha256: None,
        };
        let manifest = vec![entry("config/geo.toml"), entry("mods/map.jar"), entry("mods/new.jar")];
        let scan = diff_verify_manifest(&manifest, tmp.path(), &[]).await.unwrap();
        assert_eq!(scan.valid.len(), 2);
        assert_eq!(scan.missing.len(), 1);
        assert_eq!(scan.missing[0].path, "mods/new.jar");
    }

    #[test]
    fn ignored_paths_respect_folder_boundaries() {
        let ignored = vec!["launcher_config".to_string(), "options.txt".to_string()];
        assert!(is_ignored_path("launcher_config/community_mods.json", &ignored));
        assert!(is_ignored_path("options.txt", &ignored));
        assert!(!is_ignored_path("launcher_config_other/foo.jar", &ignored));
        assert!(!is_ignored_path("mods/geoventure.jar", &ignored));
    }

    #[tokio::test]
    async fn parallel_sync_downloads_missing_and_verifies_sha1_and_sha256() {
        let payload = b"geoventure-mod-binary-payload-v1";
        let expected_sha1 = hex::encode(Sha1::digest(payload));
        let expected_sha256 = hex::encode(Sha256::digest(payload));

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut req_buf = [0u8; 1024];
            let _ = socket.read(&mut req_buf).await;
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                payload.len()
            );
            socket.write_all(header.as_bytes()).await.unwrap();
            socket.write_all(payload).await.unwrap();
        });

        let tmp = tempfile::tempdir().unwrap();
        let manifest = vec![ManifestEntry {
            path: "mods/test-mod.jar".to_string(),
            url: format!("http://{addr}/mods/test-mod.jar"),
            size: Some(payload.len() as u64),
            hash: Some(expected_sha1),
            sha256: Some(expected_sha256),
        }];

        let client = reqwest::Client::new();
        let report = sync_modpack_parallel(client, &manifest, tmp.path(), &[], 4, |_| {})
            .await
            .unwrap();
        server.await.unwrap();

        assert_eq!(report.total, 1);
        assert_eq!(report.downloaded_count, 1);
        assert!(report.failed.is_empty());

        let scan_after = diff_verify_manifest(&manifest, tmp.path(), &[])
            .await
            .unwrap();
        assert_eq!(scan_after.valid.len(), 1);
        assert!(scan_after.missing.is_empty());
        assert!(scan_after.corrupted.is_empty());
    }

    // ---- Reprise d'un téléchargement et mémoire des empreintes -------------------------------

    const BODY: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz-geoventure-reprise";
    const CUT: usize = 20;

    /// Serveur local : répond aux requêtes successives avec les réponses données (en-têtes, corps)
    /// et note l'en-tête `Range` de chacune.
    async fn serve(replies: Vec<(String, Vec<u8>)>) -> (String, Arc<Mutex<Vec<Option<String>>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/mods/a.jar", listener.local_addr().unwrap());
        let ranges = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&ranges);
        tokio::spawn(async move {
            for (head, body) in replies {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut req = Vec::new();
                let mut buf = [0u8; 1024];
                while !req.windows(4).any(|w| w == b"\r\n\r\n") {
                    let n = socket.read(&mut buf).await.unwrap();
                    if n == 0 {
                        break;
                    }
                    req.extend_from_slice(&buf[..n]);
                }
                let range = String::from_utf8_lossy(&req)
                    .lines()
                    .find_map(|l| l.to_ascii_lowercase().strip_prefix("range: ").map(str::to_string));
                seen.lock().unwrap().push(range);
                let head = format!("HTTP/1.1 {head}\r\nConnection: close\r\n\r\n");
                socket.write_all(head.as_bytes()).await.unwrap();
                socket.write_all(&body).await.unwrap();
                socket.shutdown().await.unwrap();
            }
        });
        (url, ranges)
    }

    fn full() -> (String, Vec<u8>) {
        (format!("200 OK\r\nContent-Length: {}", BODY.len()), BODY.to_vec())
    }

    fn partial(start: usize, body: &[u8]) -> (String, Vec<u8>) {
        let head = format!(
            "206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {start}-{}/{}",
            body.len(),
            BODY.len() - 1,
            BODY.len()
        );
        (head, body.to_vec())
    }

    fn entry_for(url: &str) -> ManifestEntry {
        ManifestEntry {
            path: "mods/a.jar".into(),
            url: url.into(),
            size: Some(BODY.len() as u64),
            hash: Some(hex::encode(Sha1::digest(BODY))),
            sha256: None,
        }
    }

    /// Lance la synchronisation d'un dossier contenant déjà `part` dans `mods/a.jar.part`.
    async fn sync_with_part(url: &str, part: &[u8]) -> (tempfile::TempDir, SyncReport) {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join("mods")).unwrap();
        std::fs::write(tmp.path().join("mods/a.jar.part"), part).unwrap();
        let report = sync_modpack_parallel(reqwest::Client::new(), &[entry_for(url)], tmp.path(), &[], 4, |_| {})
            .await
            .unwrap();
        (tmp, report)
    }

    fn assert_installed(tmp: &tempfile::TempDir, report: &SyncReport) {
        assert!(report.failed.is_empty(), "{:?}", report.failed);
        assert_eq!(std::fs::read(tmp.path().join("mods/a.jar")).unwrap(), BODY);
        assert!(!tmp.path().join("mods/a.jar.part").exists());
    }

    fn resume_header() -> Option<String> {
        Some(format!("bytes={CUT}-"))
    }

    #[tokio::test]
    async fn resume_appends_after_a_correct_206() {
        let (url, ranges) = serve(vec![partial(CUT, &BODY[CUT..])]).await;
        let (tmp, report) = sync_with_part(&url, &BODY[..CUT]).await;
        assert_installed(&tmp, &report);
        assert_eq!(*ranges.lock().unwrap(), vec![resume_header()]);
    }

    #[tokio::test]
    async fn resume_restarts_from_zero_on_200() {
        let (url, ranges) = serve(vec![full()]).await;
        let (tmp, report) = sync_with_part(&url, &BODY[..CUT]).await;
        assert_installed(&tmp, &report);
        assert_eq!(*ranges.lock().unwrap(), vec![resume_header()]);
    }

    #[tokio::test]
    async fn resume_restarts_on_wrong_content_range_or_416() {
        let unsatisfiable = ("416 Range Not Satisfiable\r\nContent-Length: 0".to_string(), Vec::new());
        // Plage qui commence ailleurs, réponse 206 sans Content-Range, plage refusée.
        let no_range = (format!("206 Partial Content\r\nContent-Length: {}", BODY.len() - CUT), BODY[CUT..].to_vec());
        for first in [partial(0, BODY), no_range, unsatisfiable] {
            let (url, ranges) = serve(vec![first, full()]).await;
            let (tmp, report) = sync_with_part(&url, &BODY[..CUT]).await;
            assert_installed(&tmp, &report);
            assert_eq!(*ranges.lock().unwrap(), vec![resume_header(), None]);
        }
    }

    #[tokio::test]
    async fn bad_checksum_deletes_the_part_and_retries_only_once() {
        // Début du `.part` abîmé : la reprise échoue au contrôle, le fichier entier réussit.
        let (url, ranges) = serve(vec![partial(CUT, &BODY[CUT..]), full()]).await;
        let (tmp, report) = sync_with_part(&url, &[b'!'; CUT]).await;
        assert_installed(&tmp, &report);
        assert_eq!(*ranges.lock().unwrap(), vec![resume_header(), None]);

        // Serveur qui envoie toujours un mauvais contenu : deux essais, pas plus.
        let wrong = (format!("200 OK\r\nContent-Length: {}", BODY.len()), vec![b'x'; BODY.len()]);
        let (url, ranges) = serve(vec![wrong.clone(), wrong.clone(), wrong]).await;
        let (tmp, report) = sync_with_part(&url, b"").await;
        assert_eq!(report.failed.len(), 1);
        assert!(report.failed[0].error.contains("SHA-1"), "{}", report.failed[0].error);
        assert_eq!(ranges.lock().unwrap().len(), 2);
        assert!(!tmp.path().join("mods/a.jar").exists());
        assert!(!tmp.path().join("mods/a.jar.part").exists());
    }

    #[tokio::test]
    async fn interrupted_download_keeps_the_part_and_resumes() {
        // Coupure après 20 octets (longueur annoncée plus grande), puis suite demandée.
        let cut_short = (format!("200 OK\r\nContent-Length: {}", BODY.len()), BODY[..CUT].to_vec());
        let (url, ranges) = serve(vec![cut_short.clone(), partial(CUT, &BODY[CUT..])]).await;
        let (tmp, report) = sync_with_part(&url, b"").await;
        assert_installed(&tmp, &report);
        assert_eq!(*ranges.lock().unwrap(), vec![None, resume_header()]);

        // Coupure puis serveur en panne : le `.part` reste pour le prochain lancement.
        let down = ("503 Service Unavailable\r\nContent-Length: 0".to_string(), Vec::new());
        let (url, _) = serve(vec![cut_short, down.clone(), down]).await;
        let (tmp, report) = sync_with_part(&url, b"").await;
        assert_eq!(report.failed.len(), 1);
        assert_eq!(std::fs::read(tmp.path().join("mods/a.jar.part")).unwrap(), &BODY[..CUT]);
    }

    #[tokio::test]
    async fn progress_reports_remaining_bytes_without_counting_the_resumed_part() {
        let (url, _) = serve(vec![partial(CUT, &BODY[CUT..])]).await;
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join("mods")).unwrap();
        std::fs::write(tmp.path().join("mods/a.jar.part"), &BODY[..CUT]).unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&seen);
        sync_modpack_parallel(reqwest::Client::new(), &[entry_for(&url)], tmp.path(), &[], 1, move |p| {
            log.lock().unwrap().push(p)
        })
        .await
        .unwrap();
        let seen = seen.lock().unwrap();
        let last = seen.last().unwrap();
        assert_eq!((last.completed, last.total), (1, 1));
        assert_eq!(last.downloaded_bytes, (BODY.len() - CUT) as u64);
        assert_eq!(last.remaining_bytes, Some(0));
        assert!(seen.len() <= 3, "progression limitée : {}", seen.len());
    }

    #[tokio::test]
    async fn cached_scan_reads_nothing_and_download_is_always_verified() {
        let tmp = tempfile::tempdir().unwrap();
        let cache_dir = tmp.path().join("cache");
        let (url, _) = serve(vec![full()]).await;
        let manifest = [entry_for(&url)];
        let mut opts = SyncOptions::modpack(Vec::new());
        let sync = |opts: SyncOptions| {
            let (manifest, dir) = (manifest.clone(), tmp.path().to_path_buf());
            async move { sync_files(reqwest::Client::new(), &manifest, &dir, &opts, |_| {}).await.unwrap() }
        };

        opts.cache = Some(Arc::new(HashCache::load(&cache_dir)));
        assert_eq!(sync(opts.clone()).await.downloaded_count, 1);
        // Le téléchargement ne remplit pas la mémoire : le fichier est relu une fois sur le disque.
        for expected_reads in [1, 0, 0] {
            let cache = Arc::new(HashCache::load(&cache_dir));
            opts.cache = Some(Arc::clone(&cache));
            assert_eq!(sync(opts.clone()).await.valid_count, 1);
            assert_eq!(cache.reads(), expected_reads);
        }
        // Manifeste mis à jour : l'empreinte retenue ne correspond plus.
        let mut changed = manifest[0].clone();
        changed.hash = Some("0".repeat(40));
        let cache = Arc::new(HashCache::load(&cache_dir));
        opts.cache = Some(Arc::clone(&cache));
        let scan = diff_verify_with(&[changed], tmp.path(), &opts).await.unwrap();
        assert_eq!((scan.corrupted.len(), cache.reads()), (1, 0));
    }
}
