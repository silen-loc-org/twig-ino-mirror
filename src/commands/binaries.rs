use std::{
    error::Error,
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

use reqwest::header::CONTENT_TYPE;
use serde::Deserialize;

use crate::{
    commands::progress::{self, Spinner},
    error::ContextError,
};

/// Twig's binary registry accepts at most 512 MiB per asset.
const MAX_BINARY_BYTES: u64 = 512 * 1024 * 1024;

/// Read from `[package.metadata.ino.binaries]` in `Cargo.toml`.
#[derive(Debug, Clone, Deserialize)]
pub struct BinaryConfig {
    /// Registry origin, for example `https://twig.example`.
    pub registry: String,
    pub namespace: String,
    pub repository: String,
    /// Rust target triples to build, for example `x86_64-unknown-linux-gnu`.
    pub targets: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct CargoMetadata {
    packages: Vec<CargoPackage>,
    target_directory: PathBuf,
}

#[derive(Debug, Deserialize)]
struct CargoPackage {
    name: String,
    version: String,
    metadata: Option<PackageMetadata>,
}

#[derive(Debug, Deserialize)]
struct PackageMetadata {
    ino: Option<InoMetadata>,
}

#[derive(Debug, Deserialize)]
struct InoMetadata {
    binaries: Option<BinaryConfig>,
}

/// The binary registry settings read from `Cargo.toml` metadata.
#[derive(Debug)]
struct Settings {
    config: BinaryConfig,
    package: String,
    version: String,
    target_directory: PathBuf,
}

/// A configured upload, ready to build and send to the registry.
#[derive(Debug)]
pub struct Upload {
    settings: Settings,
    token: String,
}

/// Returns the upload for the crate in the current directory, or `None` when
/// binaries are not configured or no Twig token is set. Without a token the
/// build and upload are skipped with a notice rather than failing the release.
pub fn load() -> Result<Option<Upload>, Box<dyn Error>> {
    let Some(settings) = read_settings()? else {
        return Ok(None);
    };
    let Some(token) = twig_token() else {
        progress::notice("skipping binary build and upload: TWIG_TOKEN is not set");
        return Ok(None);
    };
    Ok(Some(Upload { settings, token }))
}

/// `ino binaries`: build and upload the configured binaries for the current
/// version in `Cargo.toml`. Skips with a notice when no Twig token is set.
pub fn run() -> Result<(), Box<dyn Error>> {
    let settings = read_settings()?.ok_or(
        "no [package.metadata.ino.binaries] section in Cargo.toml; add a registry, namespace, repository, and targets",
    )?;
    let Some(token) = twig_token() else {
        progress::notice("skipping binary build and upload: TWIG_TOKEN is not set");
        return Ok(());
    };
    let version = settings.version.clone();
    Upload { settings, token }.publish(&version)?;
    Ok(())
}

fn twig_token() -> Option<String> {
    std::env::var("TWIG_TOKEN")
        .or_else(|_| std::env::var("INO_TWIG_TOKEN"))
        .ok()
        .filter(|token| !token.is_empty())
}

fn read_settings() -> Result<Option<Settings>, Box<dyn Error>> {
    if !Path::new("Cargo.toml").is_file() {
        return Ok(None);
    }
    let metadata = cargo_metadata()?;
    let package = metadata
        .packages
        .into_iter()
        .next()
        .ok_or("cargo metadata returned no package")?;
    let Some(config) = package
        .metadata
        .and_then(|metadata| metadata.ino)
        .and_then(|ino| ino.binaries)
    else {
        return Ok(None);
    };
    validate_config(&config)?;
    Ok(Some(Settings {
        config,
        package: package.name,
        version: package.version,
        target_directory: metadata.target_directory,
    }))
}

impl Upload {
    /// Builds every configured target and uploads it as `version`. Returns the
    /// number of assets uploaded.
    pub fn publish(&self, version: &str) -> Result<usize, Box<dyn Error>> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_mins(10))
            .build()
            .map_err(|error| ContextError::new("configuring binary upload client", error))?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|error| ContextError::new("starting binary upload runtime", error))?;

        let mut published = 0;
        for target in &self.settings.config.targets {
            let artifact = self.build(target)?;
            let bytes = read_artifact(&artifact)?;
            let filename =
                asset_filename(&self.settings.package, target, target.contains("windows"));
            runtime.block_on(self.upload(&client, version, &filename, bytes))?;
            published += 1;
        }
        Ok(published)
    }

    fn build(&self, target: &str) -> Result<PathBuf, Box<dyn Error>> {
        progress::notice(&format!("building {} for {target}", self.settings.package));
        let status = progress::run_command(Command::new("cargo").args([
            "build",
            "--release",
            "--locked",
            "--target",
            target,
        ]))
        .map_err(|error| {
            ContextError::new(format!("starting `cargo build` for {target}"), error)
        })?;
        if !status.success() {
            return Err(format!("`cargo build` for {target} failed ({status})").into());
        }
        let executable = if target.contains("windows") {
            ".exe"
        } else {
            ""
        };
        let artifact = self
            .settings
            .target_directory
            .join(target)
            .join("release")
            .join(format!("{}{executable}", self.settings.package));
        if !artifact.is_file() {
            return Err(format!("cargo build did not produce {}", artifact.display()).into());
        }
        Ok(artifact)
    }

    async fn upload(
        &self,
        client: &reqwest::Client,
        version: &str,
        filename: &str,
        bytes: Vec<u8>,
    ) -> Result<(), Box<dyn Error>> {
        let size = bytes.len();
        let url = binary_url(&self.settings.config, version, filename)?;
        let spinner = Spinner::start(format!("Uploading {filename} ({size} bytes) to Twig"));
        let response = client
            .put(url)
            .bearer_auth(&self.token)
            .header(CONTENT_TYPE, "application/octet-stream")
            .body(bytes)
            .send()
            .await
            .map_err(|error| ContextError::new(format!("uploading `{filename}` to Twig"), error));
        drop(spinner);
        let response = response?;
        let status = response.status();
        if status.is_success() {
            progress::notice(&format!(
                "uploaded {filename} ({size} bytes) to {}/{} v{version}",
                self.settings.config.namespace, self.settings.config.repository
            ));
            return Ok(());
        }
        let detail = response.text().await.unwrap_or_default();
        let detail = detail.trim();
        let message = match status.as_u16() {
            400 => format!("Twig rejected `{filename}` as an invalid binary (HTTP 400): {detail}"),
            401 | 403 => format!(
                "Twig rejected the binary upload for `{filename}` (HTTP {}); TWIG_TOKEN needs push permission for {}/{}",
                status.as_u16(),
                self.settings.config.namespace,
                self.settings.config.repository
            ),
            409 => format!(
                "Twig refused `{filename}` because version {version} is older than its three retained releases"
            ),
            413 => format!("`{filename}` exceeds Twig's binary upload limit"),
            code => {
                format!("Twig rejected the binary upload for `{filename}` (HTTP {code}): {detail}")
            }
        };
        Err(message.into())
    }
}

fn cargo_metadata() -> Result<CargoMetadata, Box<dyn Error>> {
    let output = Command::new("cargo")
        .args(["metadata", "--no-deps", "--format-version", "1"])
        .output()
        .map_err(|error| ContextError::new("starting `cargo metadata`", error))?;
    if !output.status.success() {
        return Err(format!(
            "`cargo metadata` failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )
        .into());
    }
    Ok(serde_json::from_slice(&output.stdout)
        .map_err(|error| ContextError::new("parsing `cargo metadata` output", error))?)
}

fn validate_config(config: &BinaryConfig) -> Result<(), Box<dyn Error>> {
    let url = reqwest::Url::parse(&config.registry).map_err(|error| {
        format!(
            "binary registry `{}` is not a URL: {error}",
            config.registry
        )
    })?;
    if !matches!(url.scheme(), "https" | "http") {
        return Err(format!("binary registry `{}` must use https", config.registry).into());
    }
    for (field, value) in [
        ("namespace", &config.namespace),
        ("repository", &config.repository),
    ] {
        if value.is_empty()
            || !value.chars().all(|character| {
                character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.')
            })
        {
            return Err(format!(
                "binaries {field} `{value}` must contain only letters, digits, '-', '_' or '.'"
            )
            .into());
        }
    }
    if config.targets.is_empty() {
        return Err("[package.metadata.ino.binaries] needs at least one target".into());
    }
    Ok(())
}

fn read_artifact(path: &Path) -> Result<Vec<u8>, Box<dyn Error>> {
    let size = fs::metadata(path)
        .map_err(|error| ContextError::new(format!("reading `{}`", path.display()), error))?
        .len();
    if size > MAX_BINARY_BYTES {
        return Err(format!(
            "`{}` is {size} bytes, over Twig's 512 MiB binary limit",
            path.display()
        )
        .into());
    }
    fs::read(path)
        .map_err(|error| ContextError::new(format!("reading `{}`", path.display()), error).into())
}

fn binary_url(
    config: &BinaryConfig,
    version: &str,
    filename: &str,
) -> Result<reqwest::Url, Box<dyn Error>> {
    let base = config.registry.trim_end_matches('/');
    let path = format!(
        "{base}/api/v1/namespaces/{}/repositories/{}/binaries/{version}/{filename}",
        config.namespace, config.repository
    );
    Ok(reqwest::Url::parse(&path)?)
}

fn asset_filename(package: &str, target: &str, windows: bool) -> String {
    format!("{package}-{target}{}", if windows { ".exe" } else { "" })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(registry: &str) -> BinaryConfig {
        BinaryConfig {
            registry: registry.to_owned(),
            namespace: "twig".to_owned(),
            repository: "ino".to_owned(),
            targets: vec!["x86_64-unknown-linux-gnu".to_owned()],
        }
    }

    #[test]
    fn derives_binary_asset_filenames() {
        assert_eq!(
            asset_filename("ino", "x86_64-unknown-linux-gnu", false),
            "ino-x86_64-unknown-linux-gnu"
        );
        assert_eq!(
            asset_filename("ino", "x86_64-pc-windows-gnu", true),
            "ino-x86_64-pc-windows-gnu.exe"
        );
    }

    #[test]
    fn builds_the_registry_upload_url() {
        let url = binary_url(&config("https://twig.example/"), "0.5.22", "ino-x86_64").unwrap();
        assert_eq!(
            url.as_str(),
            "https://twig.example/api/v1/namespaces/twig/repositories/ino/binaries/0.5.22/ino-x86_64"
        );
    }

    #[test]
    fn rejects_unusable_registry_settings() {
        assert!(validate_config(&config("ftp://twig.example")).is_err());
        assert!(validate_config(&config("not a url")).is_err());
        let mut bad_namespace = config("https://twig.example");
        bad_namespace.namespace = "twig/../x".to_owned();
        assert!(validate_config(&bad_namespace).is_err());
        let mut no_targets = config("https://twig.example");
        no_targets.targets.clear();
        assert!(validate_config(&no_targets).is_err());
        assert!(validate_config(&config("https://twig.example")).is_ok());
    }
}
