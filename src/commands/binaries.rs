use std::{
    error::Error,
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

use reqwest::header::CONTENT_TYPE;
use serde::Deserialize;

use crate::error::ContextError;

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

/// A configured upload: the binary registry settings plus the Twig token.
#[derive(Debug)]
pub struct Upload {
    config: BinaryConfig,
    package: String,
    version: String,
    target_directory: PathBuf,
    token: String,
}

/// Reads the binary registry configuration for the crate in the current
/// directory. Returns `None` when the crate has no `binaries` section, and
/// fails before any build when the section exists but no token is set.
pub fn load() -> Result<Option<Upload>, Box<dyn Error>> {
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
    let token = std::env::var("TWIG_TOKEN")
        .or_else(|_| std::env::var("INO_TWIG_TOKEN"))
        .ok()
        .filter(|token| !token.is_empty())
        .ok_or(
            "TWIG_TOKEN must be set to upload binaries to the Twig registry (configured in [package.metadata.ino.binaries])",
        )?;
    Ok(Some(Upload {
        config,
        package: package.name,
        version: package.version,
        target_directory: metadata.target_directory,
        token,
    }))
}

/// `ino binaries`: build and upload the configured binaries for the current
/// version in `Cargo.toml`.
pub fn run() -> Result<(), Box<dyn Error>> {
    let upload = load()?.ok_or(
        "no [package.metadata.ino.binaries] section in Cargo.toml; add a registry, namespace, repository, and targets",
    )?;
    let version = upload.version.clone();
    upload.publish(&version)?;
    Ok(())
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
        for target in &self.config.targets {
            let artifact = self.build(target)?;
            let bytes = read_artifact(&artifact)?;
            let filename = asset_filename(&self.package, target, target.contains("windows"));
            runtime.block_on(self.upload(&client, version, &filename, bytes))?;
            published += 1;
        }
        Ok(published)
    }

    fn build(&self, target: &str) -> Result<PathBuf, Box<dyn Error>> {
        println!("building {} for {target}", self.package);
        let status = Command::new("cargo")
            .args(["build", "--release", "--locked", "--target", target])
            .status()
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
            .target_directory
            .join(target)
            .join("release")
            .join(format!("{}{executable}", self.package));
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
        let url = binary_url(&self.config, version, filename)?;
        let response = client
            .put(url)
            .bearer_auth(&self.token)
            .header(CONTENT_TYPE, "application/octet-stream")
            .body(bytes)
            .send()
            .await
            .map_err(|error| ContextError::new(format!("uploading `{filename}` to Twig"), error))?;
        let status = response.status();
        if status.is_success() {
            println!(
                "uploaded {filename} ({size} bytes) to {}/{} v{version}",
                self.config.namespace, self.config.repository
            );
            return Ok(());
        }
        let detail = response.text().await.unwrap_or_default();
        let detail = detail.trim();
        let message = match status.as_u16() {
            400 => format!("Twig rejected `{filename}` as an invalid binary (HTTP 400): {detail}"),
            401 | 403 => format!(
                "Twig rejected the binary upload for `{filename}` (HTTP {}); TWIG_TOKEN needs push permission for {}/{}",
                status.as_u16(),
                self.config.namespace,
                self.config.repository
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
