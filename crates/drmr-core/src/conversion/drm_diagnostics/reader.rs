use super::super::{ConversionError, files::publication, remote_metadata::Remote};
use crate::{
    concurrency::Stop,
    inspection::{self, InputFormat, Inspection},
    source::{self, pyurl},
};
use sha2::{Digest as _, Sha256};
use std::{
    fs::File,
    io::Read as _,
    path::{Path, PathBuf},
};

const INVALID: ConversionError = ConversionError("invalid-diagnostic-reference");
const UNREADABLE: ConversionError = ConversionError("diagnostic-resource-unavailable");
const LIMIT: ConversionError = ConversionError("diagnostic-resource-limit");
const MAX_PLAYLISTS: usize = 32;
const MAX_MANIFEST_BYTES: u64 = 16 * 1024 * 1024;
const MAX_MOVIE_BYTES: u64 = 16 * 1024 * 1024;
pub(super) const MAX_TOTAL_MOVIE_BYTES: u64 = 64 * 1024 * 1024;
const LOCAL_BASE: &str = "https://drmr.invalid/local-root/";

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Location {
    Local { path: PathBuf, case: LocalCase },
    Remote(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum LocalCase {
    Sensitive,
    FoldAscii,
}

impl LocalCase {
    const DEFAULT: Self = if cfg!(any(windows, target_os = "macos")) {
        Self::FoldAscii
    } else {
        Self::Sensitive
    };
}

#[derive(Clone, Copy)]
pub(super) struct ReferenceIdentity {
    pub(super) resolved: [u8; 32],
    pub(super) alias: [u8; 32],
}

struct Local {
    path: PathBuf,
    root: File,
}

impl Local {
    fn open(&self, relative: &Path) -> Result<File, ConversionError> {
        let mut dirs = Vec::new();
        let mut path = self.path.clone();
        let mut names = relative.iter().peekable();
        while let Some(name) = names.next() {
            let parent = dirs.last().unwrap_or(&self.root);
            path.push(name);
            if names.peek().is_none() {
                return publication::open_entry(parent, name, &path, false).map_err(|_| UNREADABLE);
            }
            #[cfg(windows)]
            let directory = publication::open_directory(&path, false);
            #[cfg(unix)]
            let directory = publication::open_entry(parent, name, &path, true);
            dirs.push(directory.map_err(|_| UNREADABLE)?);
        }
        Err(INVALID)
    }
}

enum Source<'a, 'p> {
    Local(Local),
    Remote(&'a mut Remote<'p>),
}

pub(super) struct Reader<'a, 'p> {
    source: Source<'a, 'p>,
    stop: Stop,
    manifests: usize,
    manifest_bytes: u64,
    remaining_movie_bytes: u64,
    digest: Sha256,
}

impl<'a, 'p> Reader<'a, 'p> {
    fn new(source: Source<'a, 'p>, stop: Stop) -> Self {
        let digest = Sha256::new_with_prefix(b"drmr-manifest-initialization-v1\0");
        Self {
            source,
            stop,
            manifests: 0,
            manifest_bytes: 0,
            remaining_movie_bytes: MAX_TOTAL_MOVIE_BYTES,
            digest,
        }
    }

    pub(super) fn local(path: &Path, stop: Stop) -> Result<(Self, Location), ConversionError> {
        let path = path.canonicalize().map_err(|_| UNREADABLE)?;
        let name = path.file_name().ok_or(UNREADABLE)?.to_os_string();
        let path = path.parent().ok_or(UNREADABLE)?.to_path_buf();
        #[cfg(windows)]
        let root = publication::open_directory(&path, false).map_err(|_| UNREADABLE)?;
        #[cfg(unix)]
        let root = {
            use rustix::fs::{Mode, OFlags};
            File::from(
                rustix::fs::open(
                    &path,
                    OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::DIRECTORY | OFlags::CLOEXEC,
                    Mode::empty(),
                )
                .map_err(|_| UNREADABLE)?,
            )
        };
        #[cfg(target_os = "macos")]
        let case = manifest_case(&root, &name);
        #[cfg(not(target_os = "macos"))]
        let case = LocalCase::DEFAULT;
        Ok((
            Self::new(Source::Local(Local { path, root }), stop),
            Location::Local {
                path: name.into(),
                case,
            },
        ))
    }

    pub(super) fn remote(remote: &'a mut Remote<'p>, stop: Stop) -> Self {
        Self::new(Source::Remote(remote), stop)
    }

    pub(super) fn check_cancelled(&self) -> Result<(), ConversionError> {
        if self.stop.is_set() {
            Err(ConversionError("cancelled"))
        } else {
            Ok(())
        }
    }

    pub(super) fn resolve(
        parent: &Location,
        bases: &[String],
        reference: &str,
    ) -> Result<Location, ConversionError> {
        let chain = bases.iter().map(String::as_str).chain([reference]);
        match parent {
            Location::Remote(url) => {
                let mut url = url.clone();
                for value in chain {
                    validate_reference(value)?;
                    url = source::child_url(&url, value).map_err(|_| INVALID)?;
                    let origin = source::origin(&url).map_err(|_| INVALID)?;
                    if url.len() > 4096
                        || !(origin.starts_with("http://") || origin.starts_with("https://"))
                    {
                        return Err(INVALID);
                    }
                }
                Ok(Location::Remote(url))
            }
            Location::Local { path, case } => Ok(Location::Local {
                path: resolve_local(path, chain)?,
                case: *case,
            }),
        }
    }

    // Compare resource roles using the same document-relative resolution as the reader.
    // Keep identifiers fixed-size even for a playlist with long repeated parent paths.
    pub(super) fn reference_id(
        parent: &Location,
        bases: &[String],
        reference: &str,
    ) -> Option<ReferenceIdentity> {
        let location = Self::resolve(parent, bases, reference).ok()?;
        let resolved = match &location {
            Location::Local { path, .. } => Sha256::digest(path.as_os_str().as_encoded_bytes()),
            Location::Remote(url) => Sha256::digest(url.split('#').next()?),
        };
        Some(ReferenceIdentity {
            resolved: resolved.into(),
            alias: Sha256::digest(Self::alias_key(&location)?).into(),
        })
    }

    pub(super) fn reference_key(
        parent: &Location,
        bases: &[String],
        reference: &str,
    ) -> Option<String> {
        let location = Self::resolve(parent, bases, reference).ok()?;
        Self::alias_key(&location)
    }

    fn alias_key(location: &Location) -> Option<String> {
        match location {
            Location::Local { path, case } => {
                let bytes = path.as_os_str().as_encoded_bytes();
                let quoted = match case {
                    LocalCase::Sensitive => pyurl::quote_from_bytes(bytes),
                    LocalCase::FoldAscii => pyurl::quote_from_bytes(&bytes.to_ascii_lowercase()),
                };
                Some(format!("file:{quoted}"))
            }
            Location::Remote(url) => {
                let parts = pyurl::urlsplit(url, "").ok()?;
                let origin = source::origin(url).ok()?;
                let path = pyurl::unquote_bytes(parts.path.as_bytes());
                let path = pyurl::quote_from_bytes(if path.is_empty() { b"/" } else { &path });
                Some(format!("{origin}{path}?{}", parts.query))
            }
        }
    }

    pub(super) fn manifest(
        &mut self,
        location: &Location,
        permit_redirects: bool,
    ) -> Result<(Vec<u8>, Location), ConversionError> {
        self.check_cancelled()?;
        if self.manifests >= MAX_PLAYLISTS || self.manifest_bytes >= MAX_MANIFEST_BYTES {
            return Err(LIMIT);
        }
        self.manifests += 1;
        let budget = (MAX_MANIFEST_BYTES - self.manifest_bytes).min(inspection::MAX_MANIFEST_BYTES);
        let (bytes, effective) = match (&mut self.source, location) {
            (Source::Local(local), Location::Local { path, .. }) => {
                let mut file = local.open(path)?;
                let mut bytes = Vec::new();
                let prefix = (&mut file).take(64.min(budget)).read_to_end(&mut bytes);
                let count = bytes.len() as u64;
                self.manifest_bytes += count;
                prefix.map_err(|_| UNREADABLE)?;
                if !matches!(
                    inspection::format_hint(&bytes),
                    Some(InputFormat::Dash | InputFormat::Hls)
                ) {
                    return Err(ConversionError("drm-diagnostics-manifest-required"));
                }
                let remainder = file.take(budget - count + 1).read_to_end(&mut bytes);
                self.manifest_bytes += bytes.len() as u64 - count;
                remainder.map_err(|_| UNREADABLE)?;
                (bytes, location.clone())
            }
            (Source::Remote(remote), Location::Remote(url)) => {
                let (bytes, effective) = remote.diagnostic_manifest(url, permit_redirects)?;
                self.manifest_bytes += bytes.len() as u64;
                (bytes, Location::Remote(effective))
            }
            _ => return Err(INVALID),
        };
        if bytes.len() as u64 > budget {
            return Err(LIMIT);
        }
        self.record(b'M', &bytes);
        Ok((bytes, effective))
    }

    pub(super) fn movie(
        &mut self,
        location: &Location,
        range: Option<(u64, u64)>,
    ) -> Result<Inspection, ConversionError> {
        self.check_cancelled()?;
        let bytes = match (&mut self.source, location) {
            (Source::Local(local), Location::Local { path, .. }) => {
                inspection::drm_initialization_bytes(
                    local.open(path)?,
                    range,
                    &mut self.remaining_movie_bytes,
                    128,
                )
                .map_err(|error| ConversionError(error.0))?
            }
            (Source::Remote(remote), Location::Remote(url)) => {
                let bytes = remote.diagnostic_movie(
                    url,
                    range,
                    self.remaining_movie_bytes.min(MAX_MOVIE_BYTES),
                )?;
                self.remaining_movie_bytes -= bytes.len() as u64;
                bytes
            }
            _ => return Err(INVALID),
        };
        let value = inspection::inspect_drm_initialization(&bytes)
            .map_err(|error| ConversionError(error.0))?;
        self.record(b'I', &bytes);
        Ok(value)
    }

    fn record(&mut self, kind: u8, bytes: &[u8]) {
        self.digest.update([kind]);
        self.digest.update((bytes.len() as u64).to_be_bytes());
        self.digest.update(bytes);
    }

    pub(super) fn digest(&self) -> String {
        hex::encode(self.digest.clone().finalize())
    }
}

fn validate_reference(value: &str) -> Result<(), ConversionError> {
    if value.is_empty() || value.len() > 4096 || value.chars().any(char::is_control) {
        return Err(INVALID);
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn manifest_case(root: &File, name: &std::ffi::OsStr) -> LocalCase {
    use std::os::fd::AsFd as _;

    const MAX_DIRECTORY_DEPTH: usize = 8;
    let mut remaining_entries = 64;
    probe_case(root.as_fd(), name)
        .or_else(|| probe_directory_case(root.as_fd(), &mut remaining_entries, MAX_DIRECTORY_DEPTH))
        .unwrap_or(LocalCase::DEFAULT)
}

#[cfg(target_os = "macos")]
fn probe_directory_case(
    root: std::os::fd::BorrowedFd<'_>,
    remaining: &mut usize,
    depth: usize,
) -> Option<LocalCase> {
    use rustix::fs::{Dir, FileType, Mode, OFlags, fstat, openat};
    use std::os::{fd::AsFd as _, unix::ffi::OsStrExt as _};

    let device = fstat(root).ok()?.st_dev;
    for entry in Dir::read_from(root).ok()? {
        *remaining = remaining.checked_sub(1)?;
        let Ok(entry) = entry else { continue };
        let name = entry.file_name();
        if matches!(name.to_bytes(), b"." | b"..") {
            continue;
        }
        if let Some(case) = probe_case(root, std::ffi::OsStr::from_bytes(name.to_bytes())) {
            return Some(case);
        }
        // A numeric package directory can contain the first usable sample name.
        if depth > 0
            && entry.file_type() == FileType::Directory
            && let Ok(child) = openat(
                root,
                name,
                OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::DIRECTORY | OFlags::CLOEXEC,
                Mode::empty(),
            )
            && fstat(&child).is_ok_and(|stat| stat.st_dev == device)
            && let Some(case) = probe_directory_case(child.as_fd(), remaining, depth - 1)
        {
            return Some(case);
        }
    }
    None
}

#[cfg(target_os = "macos")]
fn probe_case(root: std::os::fd::BorrowedFd<'_>, name: &std::ffi::OsStr) -> Option<LocalCase> {
    use rustix::fs::{AtFlags, statat};
    use rustix::io::Errno;
    use std::os::unix::ffi::OsStrExt as _;

    let flags = AtFlags::SYMLINK_NOFOLLOW;
    let original = statat(root, name, flags).ok()?;
    let identity = (original.st_dev, original.st_ino);
    let bytes = name.as_bytes();
    let letters = bytes
        .iter()
        .enumerate()
        .filter(|(_, byte)| byte.is_ascii_alphabetic())
        .take(2);
    for (index, _) in letters {
        let mut alternate = bytes.to_vec();
        alternate[index] ^= b'a' ^ b'A';
        let alternate = std::ffi::OsStr::from_bytes(&alternate);
        match statat(root, alternate, flags) {
            Ok(found) if (found.st_dev, found.st_ino) == identity => {
                // Multiple links can represent distinct spellings in this
                // directory. Try the next case variant before assuming folding.
                if original.st_nlink == 1 {
                    return Some(LocalCase::FoldAscii);
                }
            }
            Ok(_) | Err(Errno::NOENT) => {
                // A manifest replaced during the probe cannot establish that
                // this directory distinguishes the two spellings.
                return statat(root, name, flags)
                    .is_ok_and(|found| (found.st_dev, found.st_ino) == identity)
                    .then_some(LocalCase::Sensitive);
            }
            Err(_) => (),
        }
    }
    None
}

fn resolve_local<'a>(
    parent: &Path,
    chain: impl Iterator<Item = &'a str>,
) -> Result<PathBuf, ConversionError> {
    let escaped_path = parent
        .iter()
        .map(|part| pyurl::quote_from_bytes(part.as_encoded_bytes()))
        .collect::<Vec<_>>()
        .join("/");
    let mut url = format!("{LOCAL_BASE}{escaped_path}");
    for reference in chain {
        validate_reference(reference)?;
        if reference.starts_with('/') || reference.contains(['\\', ':', '?', '#']) {
            return Err(INVALID);
        }
        url = source::child_url(&url, reference).map_err(|_| INVALID)?;
        if !url.starts_with(LOCAL_BASE) || url.len() > 4096 {
            return Err(INVALID);
        }
    }
    let relative = url.strip_prefix(LOCAL_BASE).ok_or(INVALID)?;
    let mut path = PathBuf::new();
    for part in relative.split('/') {
        let name = String::from_utf8(pyurl::unquote_bytes(part.as_bytes())).map_err(|_| INVALID)?;
        if matches!(name.as_str(), "" | "." | "..")
            || name.contains(['/', '\\', ':'])
            || name.chars().any(char::is_control)
        {
            return Err(INVALID);
        }
        #[cfg(windows)]
        crate::native::validate_windows_relative_path(&name).map_err(|_| INVALID)?;
        path.push(name);
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directory_case_policy_only_changes_the_alias_identity() {
        for case in [LocalCase::Sensitive, LocalCase::FoldAscii] {
            let source = Location::Local {
                path: "manifest.mpd".into(),
                case,
            };
            let bases = ["assets/".into()];
            let upper = Reader::reference_id(&source, &bases, "Init.mp4").unwrap();
            let lower = Reader::reference_id(&source, &bases, "init.mp4").unwrap();
            assert_ne!(upper.resolved, lower.resolved);
            assert_eq!(upper.alias == lower.alias, case == LocalCase::FoldAscii);
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn local_aliases_follow_the_manifest_directory_case_behavior() {
        let directory = tempfile::tempdir().unwrap();
        let manifest = directory.path().join("manifest.mpd");
        let alternate = directory.path().join("Manifest.mpd");
        std::fs::write(&manifest, b"<MPD/>").unwrap();
        std::fs::write(directory.path().join("Init.mp4"), []).unwrap();
        let case_sensitive = !alternate.exists();
        if case_sensitive {
            std::fs::write(directory.path().join("init.mp4"), []).unwrap();
            // Identical inode numbers for one alternate spelling alone do not
            // establish case folding when both spellings can be hard links.
            std::fs::hard_link(&manifest, &alternate).unwrap();
        }
        let (_, source) = Reader::local(&manifest, Stop::new()).unwrap();
        let initialization = Reader::reference_key(&source, &[], "Init.mp4").unwrap();
        let media = Reader::reference_key(&source, &[], "init.mp4").unwrap();
        assert_eq!(initialization == media, !case_sensitive);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn local_aliases_probe_a_sibling_when_manifest_name_has_no_ascii_case() {
        let directory = tempfile::tempdir().unwrap();
        let manifest = directory.path().join("123");
        std::fs::write(&manifest, b"<MPD/>").unwrap();
        std::fs::write(directory.path().join("Init.mp4"), []).unwrap();
        let case_sensitive = !directory.path().join("init.mp4").exists();
        let (_, source) = Reader::local(&manifest, Stop::new()).unwrap();
        let initialization = Reader::reference_key(&source, &[], "Init.mp4").unwrap();
        let media = Reader::reference_key(&source, &[], "init.mp4").unwrap();
        assert_eq!(initialization == media, !case_sensitive);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn local_aliases_probe_numeric_directories_when_the_root_has_no_ascii_case() {
        let directory = tempfile::tempdir().unwrap();
        let manifest = directory.path().join("123");
        let resource_dir = directory.path().join("1").join("2");
        std::fs::write(&manifest, b"<MPD/>").unwrap();
        std::fs::create_dir_all(&resource_dir).unwrap();
        std::fs::write(resource_dir.join("Init.mp4"), []).unwrap();
        let case_sensitive = !resource_dir.join("init.mp4").exists();
        let (_, source) = Reader::local(&manifest, Stop::new()).unwrap();
        let initialization = Reader::reference_key(&source, &[], "1/2/Init.mp4").unwrap();
        let media = Reader::reference_key(&source, &[], "1/2/init.mp4").unwrap();
        assert_eq!(initialization == media, !case_sensitive);
    }
}
