use std::env;
use std::fs::{self, Metadata};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

/// The vault an operational Core serves. Unset, Core is the development build and
/// keeps to `Grimoire-next-dev`, its vault and its own provider homes.
pub(crate) fn operational_vault() -> Option<PathBuf> {
    env::var_os("GRIMOIRE_CORE_OPERATIONAL_VAULT").map(PathBuf::from)
}

/// The folder of LOCALAPPDATA that holds this Core's data.
fn root_name() -> &'static str {
    if operational_vault().is_some() { "Grimoire-ops" } else { "Grimoire-next-dev" }
}

/// The operational vault itself, and nothing else. Its own attributes are not
/// inspected: a synchronised folder such as Dropbox is a reparse point.
fn validate_operational_vault(path: &Path) -> Option<PathBuf> {
    let vault = operational_vault()?;
    (is_local_absolute(&vault) && vault.is_dir() && path == vault).then_some(vault)
}

pub(crate) fn fixture_path() -> Option<PathBuf> {
    let path = PathBuf::from(env::var_os("GRIMOIRE_CORE_DB_PATH")?);
    let local_app_data = PathBuf::from(env::var_os("LOCALAPPDATA")?);
    if !is_local_absolute(&path) || !is_local_absolute(&local_app_data) {
        return None;
    }

    let directory = local_app_data.join(root_name()).join("db");
    let parent = path.parent()?;
    if parent.as_os_str() != directory.as_os_str() {
        return None;
    }

    // Walk from the drive root so metadata lookup cannot traverse a junction or symlink.
    let ancestors: Vec<_> = parent.ancestors().collect();
    for ancestor in ancestors.into_iter().rev() {
        let metadata = fs::symlink_metadata(ancestor).ok()?;
        if !metadata.is_dir() || is_link(&metadata) {
            return None;
        }
    }
    if !matches_canonical_path(parent) || !is_safe_file(&path) {
        return None;
    }

    // SQLite can open or remove these files during startup and recovery.
    for suffix in ["-journal", "-wal", "-shm"] {
        let mut sidecar = path.as_os_str().to_owned();
        sidecar.push(suffix);
        if !is_safe_file(Path::new(&sidecar)) {
            return None;
        }
    }
    Some(path)
}

/// The folder providers work in unless a run names a project folder inside it.
pub(crate) fn resolve_provider_root() -> Option<PathBuf> {
    match env::var_os("GRIMOIRE_CORE_WORK_DIR") {
        Some(raw) => validate_provider_work_dir(&PathBuf::from(raw)),
        None => resolve_isolated_vault_root(),
    }
}

pub(crate) fn validate_isolated_work_dir(path: &Path) -> Option<PathBuf> {
    validate_isolated_dir(path, "vault")
}

/// Where providers may work: the isolated vault, or a development checkout under `workspaces`.
pub(crate) fn validate_provider_work_dir(path: &Path) -> Option<PathBuf> {
    if operational_vault().is_some() {
        return validate_operational_vault(path);
    }
    if let Some(directory) = validate_isolated_dir(path, "vault") {
        return Some(directory);
    }
    let directory = validate_isolated_dir(path, "workspaces")?;
    let workspaces = PathBuf::from(env::var_os("LOCALAPPDATA")?)
        .join("Grimoire-next-dev").join("workspaces");
    (directory != workspaces).then_some(directory)
}

pub(crate) fn validate_isolated_provider_home(path: &Path) -> Option<PathBuf> {
    let directory = validate_isolated_dir(path, "config")?;
    let config = PathBuf::from(env::var_os("LOCALAPPDATA")?)
        .join("Grimoire-next-dev").join("config");
    (directory != config).then_some(directory)
}

fn validate_isolated_dir(path: &Path, area: &str) -> Option<PathBuf> {
    let local_app_data = PathBuf::from(env::var_os("LOCALAPPDATA")?);
    if !is_local_absolute(path) || !is_local_absolute(&local_app_data) {
        return None;
    }

    let root = local_app_data.join("Grimoire-next-dev").join(area);
    let within_root = path.ancestors().any(|ancestor| {
        #[cfg(windows)]
        {
            ancestor
                .to_str()
                .zip(root.to_str())
                .is_some_and(|(a, b)| a.eq_ignore_ascii_case(b))
        }
        #[cfg(not(windows))]
        {
            ancestor.as_os_str() == root.as_os_str()
        }
    });
    if !within_root {
        return None;
    }

    let ancestors: Vec<_> = path.ancestors().collect();
    for ancestor in ancestors.into_iter().rev() {
        let metadata = fs::symlink_metadata(ancestor).ok()?;
        if !metadata.is_dir() || is_link(&metadata) {
            return None;
        }
    }
    if !matches_canonical_path(path) {
        return None;
    }
    Some(path.to_path_buf())
}

pub(crate) fn validate_executable_path(path: &Path) -> Option<PathBuf> {
    if !is_local_absolute(path) {
        return None;
    }
    let parent = path.parent()?;
    let ancestors: Vec<_> = parent.ancestors().collect();
    for ancestor in ancestors.into_iter().rev() {
        let metadata = fs::symlink_metadata(ancestor).ok()?;
        if !metadata.is_dir() || is_link(&metadata) {
            return None;
        }
    }
    let metadata = fs::symlink_metadata(path).ok()?;
    if !metadata.is_file() || is_link(&metadata) || !matches_canonical_path(path) {
        return None;
    }
    Some(path.to_path_buf())
}

pub(crate) fn resolve_isolated_vault_root() -> Option<PathBuf> {
    if let Some(vault) = operational_vault() {
        return validate_operational_vault(&vault);
    }
    if let Some(configured) = env::var_os("GRIMOIRE_CORE_VAULT_ROOT") {
        return validate_isolated_work_dir(&PathBuf::from(configured));
    }
    let local_app_data = PathBuf::from(env::var_os("LOCALAPPDATA")?);
    let default_vault = local_app_data.join("Grimoire-next-dev").join("vault");
    validate_isolated_work_dir(&default_vault)
}

pub(crate) fn is_safe_file(path: &Path) -> bool {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            metadata.is_file()
                && !is_link(&metadata)
                && matches_canonical_path(path)
                && has_one_link(path, &metadata)
        }
        Err(error) => error.kind() == ErrorKind::NotFound,
    }
}

/// Of a file `is_safe_file` would take: what tells it from another put in its place with the same
/// size and modification time, which is its identity and the time the file system last changed it (a
/// time a copy cannot carry over). `metadata` is the file's own, not followed. `None` if it is unsafe.
#[cfg(windows)]
pub(crate) fn safe_file_stamp(path: &Path, metadata: &Metadata) -> Option<String> {
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_REPARSE_POINT, FILE_BASIC_INFO, FILE_FLAG_OPEN_REPARSE_POINT,
        FileBasicInfo, GetFileInformationByHandle, GetFileInformationByHandleEx,
    };

    if !metadata.is_file() || is_link(metadata) || !matches_canonical_path(path) {
        return None;
    }
    let file = fs::OpenOptions::new().access_mode(0).custom_flags(FILE_FLAG_OPEN_REPARSE_POINT).open(path).ok()?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // The live handle and initialized output buffer are valid for the duration of this call.
    let result = unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) };
    if result == 0 || info.nNumberOfLinks != 1 || info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return None;
    }
    let mut basic = FILE_BASIC_INFO::default();
    let size = std::mem::size_of::<FILE_BASIC_INFO>() as u32;
    // As above; the buffer is of the size passed. A file system without the time leaves it 0.
    let result = unsafe {
        GetFileInformationByHandleEx(file.as_raw_handle(), FileBasicInfo, (&raw mut basic).cast(), size)
    };
    let changed = if result == 0 { 0 } else { basic.ChangeTime };
    Some(format!("{}:{}:{}:{changed}", info.dwVolumeSerialNumber, info.nFileIndexHigh, info.nFileIndexLow))
}

#[cfg(unix)]
pub(crate) fn safe_file_stamp(path: &Path, metadata: &Metadata) -> Option<String> {
    use std::os::unix::fs::MetadataExt;

    (metadata.is_file() && !is_link(metadata) && matches_canonical_path(path) && metadata.nlink() == 1)
        .then(|| format!("{}:{}:{}.{}", metadata.dev(), metadata.ino(), metadata.ctime(), metadata.ctime_nsec()))
}

#[cfg(windows)]
pub(crate) fn is_local_absolute(path: &Path) -> bool {
    let Some(path) = path.to_str() else {
        return false;
    };
    let [drive, b':', b'\\', ..] = path.as_bytes() else {
        return false;
    };
    drive.is_ascii_alphabetic()
        && (path.len() == 3 || path[3..].split('\\').all(is_windows_component))
}

#[cfg(windows)]
fn is_windows_component(component: &str) -> bool {
    if component.is_empty()
        || component.ends_with(['.', ' '])
        || component.chars().any(|ch| {
            ch <= '\u{1f}' || matches!(ch, '/' | '<' | '>' | ':' | '"' | '|' | '?' | '*')
        })
    {
        return false;
    }
    let stem = component.split('.').next().unwrap().trim_end_matches(' ');
    let stem = stem.to_ascii_uppercase();
    !matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
        && !stem
            .strip_prefix("COM")
            .or_else(|| stem.strip_prefix("LPT"))
            .is_some_and(|suffix| {
                matches!(suffix.as_bytes(), [b'0'..=b'9']) || matches!(suffix, "¹" | "²" | "³")
            })
}

#[cfg(unix)]
pub(crate) fn is_local_absolute(path: &Path) -> bool {
    path.is_absolute() && path.components().collect::<PathBuf>().as_os_str() == path.as_os_str()
}

#[cfg(windows)]
pub(crate) fn is_valid_relative_component(component: &str) -> bool {
    is_windows_component(component)
}

#[cfg(not(windows))]
pub(crate) fn is_valid_relative_component(component: &str) -> bool {
    !component.is_empty()
        && component != "."
        && component != ".."
        && !component.contains(['/', '\0'])
}

pub(crate) fn matches_canonical_path(path: &Path) -> bool {
    fs::canonicalize(path).is_ok_and(|canonical| {
        #[cfg(windows)]
        return canonical
            .to_str()
            .and_then(|path| path.strip_prefix(r"\\?\"))
            .zip(path.to_str())
            .is_some_and(|(canonical, path)| canonical.eq_ignore_ascii_case(path));
        #[cfg(unix)]
        return canonical.as_os_str() == path.as_os_str();
    })
}

#[cfg(windows)]
pub(crate) fn is_link(metadata: &Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

    metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(unix)]
pub(crate) fn is_link(metadata: &Metadata) -> bool {
    metadata.is_symlink()
}

#[cfg(windows)]
fn has_one_link(path: &Path, _: &Metadata) -> bool {
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT,
        GetFileInformationByHandle,
    };

    let Ok(file) = fs::OpenOptions::new()
        .access_mode(0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
    else {
        return false;
    };
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // The live handle and initialized output buffer are valid for the duration of this call.
    let result = unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) };
    result != 0 && info.nNumberOfLinks == 1 && info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT == 0
}

#[cfg(unix)]
fn has_one_link(_: &Path, metadata: &Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;

    metadata.nlink() == 1
}
