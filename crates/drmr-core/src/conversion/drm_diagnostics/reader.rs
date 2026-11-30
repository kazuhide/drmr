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
    Local(PathBuf),
    Remote(String),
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
        let name = path.file_name().ok_or(UNREADABLE)?.into();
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
        Ok((
            Self::new(Source::Local(Local { path, root }), stop),
            Location::Local(name),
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
                    source::origin(&url).map_err(|_| INVALID)?;
                    if url.len() > 4096 {
                        return Err(INVALID);
                    }
                }
                Ok(Location::Remote(url))
            }
            Location::Local(path) => resolve_local(path, chain).map(Location::Local),
        }
    }

    // Compare resource roles using the same document-relative resolution as the reader.
    // Keep identifiers fixed-size even for a playlist with long repeated parent paths.
    pub(super) fn reference_id(
        parent: &Location,
        bases: &[String],
        reference: &str,
    ) -> Option<[u8; 32]> {
        Some(Sha256::digest(Self::reference_key(parent, bases, reference)?).into())
    }

    pub(super) fn reference_key(
        parent: &Location,
        bases: &[String],
        reference: &str,
    ) -> Option<String> {
        let location = Self::resolve(parent, bases, reference).ok()?;
        match location {
            Location::Local(path) => {
                #[cfg(any(windows, target_os = "macos"))]
                let path = PathBuf::from(path.to_string_lossy().to_ascii_lowercase());
                Some(format!(
                    "file:{}",
                    pyurl::quote_from_bytes(path.as_os_str().as_encoded_bytes())
                ))
            }
            Location::Remote(url) => {
                let parts = pyurl::urlsplit(&url, "").ok()?;
                let origin = source::origin(&url).ok()?;
                let path = pyurl::unquote_bytes(parts.path.as_bytes());
                let path = pyurl::quote_from_bytes(if path.is_empty() { b"/" } else { &path });
                Some(format!("{origin}{path}?{}", parts.query))
            }
        }
    }

    pub(super) fn manifest(
        &mut self,
        location: &Location,
    ) -> Result<(Vec<u8>, Location), ConversionError> {
        self.check_cancelled()?;
        if self.manifests >= MAX_PLAYLISTS || self.manifest_bytes >= MAX_MANIFEST_BYTES {
            return Err(LIMIT);
        }
        self.manifests += 1;
        let budget = (MAX_MANIFEST_BYTES - self.manifest_bytes).min(inspection::MAX_MANIFEST_BYTES);
        let (bytes, effective) = match (&mut self.source, location) {
            (Source::Local(local), Location::Local(path)) => {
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
                let (bytes, effective) = remote.diagnostic_manifest(url)?;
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
            (Source::Local(local), Location::Local(path)) => inspection::drm_initialization_bytes(
                local.open(path)?,
                range,
                &mut self.remaining_movie_bytes,
                128,
            )
            .map_err(|error| ConversionError(error.0))?,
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
