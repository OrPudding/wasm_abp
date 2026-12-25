use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock, Weak};

static DIRECTORY: OnceLock<RwLock<Option<PathBuf>>> = OnceLock::new();
static NEXT_WRITE: AtomicU64 = AtomicU64::new(0);
const HEADER: &[u8] = b"OBWASM01";

fn directory() -> &'static RwLock<Option<PathBuf>> {
    DIRECTORY.get_or_init(|| RwLock::new(None))
}

pub fn configure(path: &str) -> Result<(), String> {
    let mut root = directory().write().unwrap();
    if path.is_empty() {
        *root = None;
        return Ok(());
    }
    let path = PathBuf::from(path);
    if !path.is_absolute() {
        return Err("Compilation cache path must be absolute".into());
    }
    *root = Some(path);
    Ok(())
}

pub struct CompilationCache<T> {
    objects: Mutex<HashMap<String, Arc<Mutex<Weak<T>>>>>,
    memory_hits: AtomicU64,
    disk_hits: AtomicU64,
    compilations: AtomicU64,
    disk_errors: AtomicU64,
}

impl<T> Default for CompilationCache<T> {
    fn default() -> Self {
        Self {
            objects: Mutex::new(HashMap::new()),
            memory_hits: AtomicU64::new(0),
            disk_hits: AtomicU64::new(0),
            compilations: AtomicU64::new(0),
            disk_errors: AtomicU64::new(0),
        }
    }
}

impl<T: Send + Sync + 'static> CompilationCache<T> {
    pub fn acquire(
        &self,
        bytes: &[u8],
        environment: impl Hash,
        kind: &str,
        deserialize: impl Fn(&[u8]) -> Result<T, String>,
        compile: impl FnOnce() -> Result<T, String>,
        serialize: impl FnOnce(&T) -> Result<Vec<u8>, String>,
    ) -> Result<Arc<T>, String> {
        let digest = Sha256::digest(bytes);
        let mut source = String::with_capacity(digest.len() * 2);
        for byte in digest {
            use std::fmt::Write;
            let _ = write!(&mut source, "{byte:02x}");
        }
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        (env!("ORONBOX_RUNTIME_BUILD"), environment, kind).hash(&mut hasher);
        let fingerprint = format!("{:016x}", hasher.finish());
        let key = format!("{fingerprint}/{source}");
        let slot = {
            let mut objects = self.objects.lock().unwrap();
            objects.retain(|_, slot| {
                Arc::strong_count(slot) > 1
                    || slot
                        .try_lock()
                        .map_or(true, |object| object.strong_count() > 0)
            });
            objects
                .entry(key)
                .or_insert_with(|| Arc::new(Mutex::new(Weak::new())))
                .clone()
        };
        // A per-content lock merges concurrent requests without serializing other modules.
        let mut cached = slot.lock().unwrap();
        if let Some(object) = cached.upgrade() {
            self.memory_hits.fetch_add(1, Ordering::Relaxed);
            if let Some(root) = directory().read().unwrap().as_ref() {
                touch(&root.join(&fingerprint).join(format!("{source}.cwasm")));
            }
            return Ok(object);
        }
        let root = directory().read().unwrap();
        let path = root
            .as_ref()
            .map(|root| root.join(&fingerprint).join(format!("{source}.cwasm")));
        if let Some(path) = &path {
            match read_artifact(path).and_then(|bytes| deserialize(&bytes)) {
                Ok(object) => {
                    self.disk_hits.fetch_add(1, Ordering::Relaxed);
                    touch(path);
                    let object = Arc::new(object);
                    *cached = Arc::downgrade(&object);
                    track(path, &object);
                    return Ok(object);
                }
                Err(_) if path.exists() => {
                    self.disk_errors.fetch_add(1, Ordering::Relaxed);
                }
                Err(_) => {}
            }
        }
        let object = Arc::new(compile()?);
        self.compilations.fetch_add(1, Ordering::Relaxed);
        if let Some(path) = &path {
            if serialize(&object)
                .and_then(|bytes| write_artifact(path, &bytes))
                .is_err()
            {
                self.disk_errors.fetch_add(1, Ordering::Relaxed);
            }
        }
        if let Some(path) = &path {
            track(path, &object);
        }
        *cached = Arc::downgrade(&object);
        Ok(object)
    }

    pub fn diagnostics(&self) -> serde_json::Value {
        let objects = self.objects.lock().unwrap();
        serde_json::json!({
            "activeCompiledObjects": objects.values().filter(|slot| slot.lock().unwrap().strong_count() > 0).count(),
            "memoryHits": self.memory_hits.load(Ordering::Relaxed),
            "diskHits": self.disk_hits.load(Ordering::Relaxed),
            "compilations": self.compilations.load(Ordering::Relaxed),
            "diskErrors": self.disk_errors.load(Ordering::Relaxed),
            "diskEnabled": directory().read().unwrap().is_some(),
        })
    }
}

fn read_artifact(path: &Path) -> Result<Vec<u8>, String> {
    if std::fs::symlink_metadata(path)
        .map_err(|error| error.to_string())?
        .file_type()
        .is_symlink()
    {
        return Err("Compilation cache contains a symbolic link".into());
    }
    let bytes = std::fs::read(path).map_err(|error| error.to_string())?;
    let header_size = HEADER.len() + 32;
    if bytes.len() < header_size
        || &bytes[..HEADER.len()] != HEADER
        || Sha256::digest(&bytes[header_size..]).as_slice() != &bytes[HEADER.len()..header_size]
    {
        return Err("Compilation cache artifact is incomplete or corrupted".into());
    }
    Ok(bytes[header_size..].to_vec())
}

fn write_artifact(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = path.parent().unwrap();
    std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    std::fs::write(parent.join("runtime-build"), env!("ORONBOX_RUNTIME_BUILD"))
        .map_err(|e| e.to_string())?;
    let temporary = path.with_extension(format!(
        "{}.{}.part",
        std::process::id(),
        NEXT_WRITE.fetch_add(1, Ordering::Relaxed)
    ));
    let result = (|| -> std::io::Result<()> {
        let mut file = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&temporary)?;
        file.write_all(HEADER)?;
        file.write_all(&Sha256::digest(bytes))?;
        file.write_all(bytes)?;
        file.sync_all()?;
        std::fs::rename(&temporary, path)
    })();
    let _ = std::fs::remove_file(temporary);
    result.map_err(|error| error.to_string())
}

// Weak references protect active code without extending its lifetime.
type ActiveCode = Box<dyn Fn() -> bool + Send + Sync>;
static ACTIVE: OnceLock<Mutex<HashMap<PathBuf, Vec<ActiveCode>>>> = OnceLock::new();
fn active() -> &'static Mutex<HashMap<PathBuf, Vec<ActiveCode>>> {
    ACTIVE.get_or_init(Default::default)
}
fn track<T: Send + Sync + 'static>(path: &Path, object: &Arc<T>) {
    let weak = Arc::downgrade(object);
    let mut entries = active().lock().unwrap();
    entries.retain(|_, references| {
        references.retain(|alive| alive());
        !references.is_empty()
    });
    entries
        .entry(path.to_owned())
        .or_default()
        .push(Box::new(move || weak.strong_count() > 0));
}
fn touch(path: &Path) {
    if let Ok(file) = std::fs::OpenOptions::new().write(true).open(path) {
        let _ =
            file.set_times(std::fs::FileTimes::new().set_modified(std::time::SystemTime::now()));
    }
}
/// Coordinate with cache readers/writers. Missing/corrupt entries simply compile again.
pub fn prune(retained: Option<&std::collections::HashSet<String>>) -> Result<u64, String> {
    let root = directory().write().unwrap();
    let Some(root) = root.as_ref().filter(|path| path.is_dir()) else {
        return Ok(0);
    };
    let mut active = active().lock().unwrap();
    active.retain(|_, references| {
        references.retain(|alive| alive());
        !references.is_empty()
    });
    let expiry = std::time::SystemTime::now() - std::time::Duration::from_secs(7 * 24 * 60 * 60);
    let mut files = Vec::new();
    let mut total = 0u64;
    for entry in std::fs::read_dir(root).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        if !entry.file_type().map_err(|e| e.to_string())?.is_dir() {
            continue;
        }
        let old_build = std::fs::read_to_string(entry.path().join("runtime-build"))
            .ok()
            .is_some_and(|build| build != env!("ORONBOX_RUNTIME_BUILD"));
        for artifact in std::fs::read_dir(entry.path()).map_err(|e| e.to_string())? {
            let artifact = artifact.map_err(|e| e.to_string())?;
            if !artifact.file_type().map_err(|e| e.to_string())?.is_file() {
                continue;
            }
            let path = artifact.path();
            let extension = path.extension().and_then(|s| s.to_str()).unwrap_or("");
            if extension != "cwasm" && extension != "part" {
                continue;
            }
            let metadata = artifact.metadata().map_err(|e| e.to_string())?;
            let modified = metadata.modified().unwrap_or(std::time::UNIX_EPOCH);
            let source = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
            let obsolete = old_build
                || retained
                    .is_some_and(|sources| extension == "cwasm" && !sources.contains(source));
            total += metadata.len();
            files.push((modified, path, metadata.len(), obsolete));
        }
    }
    files.sort_by_key(|entry| entry.0);
    let mut removed = 0;
    for (modified, path, bytes, obsolete) in files {
        if active.contains_key(&path) {
            continue;
        }
        if obsolete || modified < expiry || total > 256 * 1024 * 1024 {
            match std::fs::remove_file(&path) {
                Ok(()) => {
                    total = total.saturating_sub(bytes);
                    removed += bytes;
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
                Err(error) => return Err(error.to_string()),
            }
        }
    }
    for entry in std::fs::read_dir(root).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        if !entry.file_type().map_err(|e| e.to_string())?.is_dir() {
            continue;
        }
        let path = entry.path();
        let remaining = std::fs::read_dir(&path)
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        if remaining
            .iter()
            .all(|file| file.file_name() == "runtime-build")
        {
            let _ = std::fs::remove_file(path.join("runtime-build"));
            let _ = std::fs::remove_dir(path);
        }
    }
    Ok(removed)
}
