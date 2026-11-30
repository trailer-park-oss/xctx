use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const MODEL_URL: &str = concat!(
    "https://huggingface.co/handy-computer/moonshine-streaming-tiny-gguf/resolve/",
    "4125c28c22a76494162094ab3566387cd92fb2f5/moonshine-streaming-tiny-Q8_0.gguf"
);
const MODEL_NAME: &str = "moonshine-streaming-tiny-Q8_0.gguf";
const MODEL_SHA: &str = "930e4622ad3a24158b91406c30c977fa6a26b34cb32d6ac3e57cfb23383a869e";
const MODEL_BYTES: u64 = 50_462_816;
const MAX_WORKER_BYTES: u64 = 128 * 1024 * 1024;
const WORKER_NAME: &str = if cfg!(windows) {
    "xctx-speech-worker.exe"
} else {
    "xctx-speech-worker"
};

/// The optional dictation files owned by this application data directory.
#[derive(Clone)]
pub struct Addon(Arc<InstallRoot>);

struct InstallRoot {
    directory: PathBuf,
    mutation: Mutex<()>,
    worker: Asset,
}

#[derive(Clone, Copy)]
struct Asset {
    name: &'static str,
    url: &'static str,
    sha: &'static str,
    bytes: u64,
}

const MODEL: Asset = Asset {
    name: MODEL_NAME,
    url: MODEL_URL,
    sha: MODEL_SHA,
    bytes: MODEL_BYTES,
};

#[cfg(debug_assertions)]
fn local_asset(url: &str) -> Option<&Path> {
    let path = Path::new(url.strip_prefix("file://")?);
    path.is_absolute().then_some(path)
}

fn accepts_worker_url(url: &str) -> bool {
    #[cfg(debug_assertions)]
    if local_asset(url).is_some() {
        return true;
    }
    url.starts_with("https://")
}

fn worker() -> Option<Asset> {
    let url = option_env!("XCTX_SPEECH_WORKER_URL")?;
    let sha = option_env!("XCTX_SPEECH_WORKER_SHA256")?;
    if !accepts_worker_url(url) || sha.len() != 64 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let bytes = option_env!("XCTX_SPEECH_WORKER_BYTES")?
        .parse::<u64>()
        .ok()
        .filter(|value| (1..=MAX_WORKER_BYTES).contains(value))?;
    Some(Asset {
        name: WORKER_NAME,
        url,
        sha,
        bytes,
    })
}

impl Addon {
    /// Locate assets below `root`; return `None` if this build has no worker metadata.
    pub fn new(root: PathBuf) -> Option<Self> {
        Some(Self(Arc::new(InstallRoot {
            directory: root.join("speech"),
            mutation: Mutex::new(()),
            worker: worker()?,
        })))
    }

    /// Total download size, excluding the local helper in development builds.
    pub fn download_bytes(&self) -> u64 {
        #[cfg(debug_assertions)]
        if local_asset(self.0.worker.url).is_some() {
            return MODEL_BYTES;
        }
        MODEL_BYTES + self.0.worker.bytes
    }

    /// Whether both compatible assets are present and have the expected size.
    pub fn installed(&self) -> bool {
        [self.0.worker, MODEL]
            .into_iter()
            .all(|asset| has_file(asset, &self.asset_directory(asset)))
    }

    /// Download and verify missing assets. Call off the UI thread.
    pub fn install(&self) -> Result<(), String> {
        let _guard = self.0.mutation.lock().map_err(|error| error.to_string())?;
        self.install_assets()
            .map_err(|error| format!("Could not install voice input: {error}"))
    }

    fn install_assets(&self) -> io::Result<()> {
        fs::create_dir_all(&self.0.directory)?;
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .https_only(true)
            .timeout_global(Some(Duration::from_secs(300)))
            .timeout_per_read(Some(Duration::from_secs(30)))
            .tls_config(
                ureq::tls::TlsConfig::builder()
                    .provider(ureq::tls::TlsProvider::NativeTls)
                    .root_certs(ureq::tls::RootCerts::PlatformVerifier)
                    .build(),
            )
            .build()
            .into();
        for asset in [MODEL, self.0.worker] {
            let target = self.asset_directory(asset);
            if has_file(asset, &target) && verify_file(asset, &target).is_ok() {
                continue;
            }
            let stage = tempfile::Builder::new()
                .prefix(".download-")
                .tempdir_in(&self.0.directory)?;
            download(&agent, asset, stage.path())?;
            #[cfg(unix)]
            if asset.name == WORKER_NAME {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(
                    stage.path().join(asset.name),
                    fs::Permissions::from_mode(0o700),
                )?;
            }
            remove_directory(&target)?;
            fs::rename(stage.path(), target)?;
        }
        Ok(())
    }

    /// Remove the worker and models, including older cached versions.
    pub fn remove(&self) -> Result<(), String> {
        let _guard = self.0.mutation.lock().map_err(|error| error.to_string())?;
        remove_directory(&self.0.directory)
            .map_err(|error| format!("Could not remove voice input: {error}"))
    }

    pub(crate) fn verified_paths(&self) -> Result<(PathBuf, PathBuf), String> {
        if !self.installed() {
            return Err("Voice input is not installed. Reinstall it and try again.".into());
        }
        let verify = |asset: Asset| {
            let dir = self
                .asset_directory(asset)
                .canonicalize()
                .map_err(|error| format!("Could not locate voice input: {error}"))?;
            verify_file(asset, &dir).map_err(|error| {
                format!("Invalid dictation asset: {error}. Remove and reinstall voice input.")
            })?;
            Ok::<_, String>(dir.join(asset.name))
        };
        Ok((verify(self.0.worker)?, verify(MODEL)?))
    }

    fn asset_directory(&self, asset: Asset) -> PathBuf {
        self.0.directory.join(asset.sha)
    }
}

fn has_file(asset: Asset, directory: &Path) -> bool {
    fs::symlink_metadata(directory.join(asset.name))
        .is_ok_and(|metadata| metadata.is_file() && metadata.len() == asset.bytes)
}

fn remove_directory(path: &Path) -> io::Result<()> {
    match fs::remove_dir_all(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

fn download(agent: &ureq::Agent, asset: Asset, destination: &Path) -> io::Result<()> {
    #[cfg(debug_assertions)]
    if let Some(path) = local_asset(asset.url) {
        return save(asset, destination, &mut File::open(path)?);
    }
    let mut response = agent.get(asset.url).call().map_err(io::Error::other)?;
    if !response.status().is_success() {
        return Err(io::Error::other(format!(
            "{}: {}",
            asset.name,
            response.status()
        )));
    }
    save(asset, destination, &mut response.body_mut().as_reader())
}

fn save(asset: Asset, destination: &Path, source: &mut impl Read) -> io::Result<()> {
    let mut file = File::create_new(destination.join(asset.name))?;
    copy_verified(asset, source, &mut file)?;
    file.sync_all()
}

fn verify_file(asset: Asset, directory: &Path) -> io::Result<()> {
    copy_verified(
        asset,
        &mut File::open(directory.join(asset.name))?,
        &mut io::sink(),
    )
}

fn copy_verified(asset: Asset, reader: &mut impl Read, output: &mut impl Write) -> io::Result<()> {
    let mut hash = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    let mut size = 0;
    loop {
        let length = match reader.read(&mut buffer) {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            result => result?,
        };
        if length == 0 {
            break;
        }
        size += length as u64;
        if size > asset.bytes {
            break;
        }
        let bytes = &buffer[..length];
        hash.update(bytes);
        output.write_all(bytes)?;
    }
    if size != asset.bytes
        || !asset
            .sha
            .eq_ignore_ascii_case(&format!("{:x}", hash.finalize()))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{} failed size or SHA-256 verification", asset.name),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_worker_sources_are_only_allowed_in_debug_builds() {
        let path = std::env::temp_dir().join("xctx-speech-worker");
        let url = format!("file://{}", path.display());
        assert_eq!(accepts_worker_url(&url), cfg!(debug_assertions));
        assert!(!accepts_worker_url("file://relative/worker"));
        assert!(!accepts_worker_url("http://example.test/worker"));
        assert!(accepts_worker_url("https://example.test/worker"));
    }

    #[test]
    fn download_requires_both_exact_size_and_digest() {
        let asset = Asset {
            name: "fixture",
            url: "",
            bytes: 3,
            sha: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
        };
        let mut output = Vec::new();
        copy_verified(asset, &mut &b"abc"[..], &mut output).unwrap();
        assert_eq!(output, b"abc");
        for bytes in [b"ab".as_slice(), b"abcd", b"xyz"] {
            assert!(copy_verified(asset, &mut &*bytes, &mut io::sink()).is_err());
        }
    }
}
