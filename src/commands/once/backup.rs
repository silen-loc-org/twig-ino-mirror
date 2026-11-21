use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Seek, SeekFrom},
    path::{Component, Path, PathBuf},
};

use flate2::{Compression, read::GzDecoder, write::GzEncoder};
use tar::{Archive, Builder, Header};

use crate::error::ContextError;

use super::{
    error::OnceError,
    model::{AppSettings, Keys, ONCE_LABEL},
    namespace::{Application, Namespace},
};

const APP_SETTINGS_ENTRY: &str = "once.application.json";
const VOLUME_SETTINGS_ENTRY: &str = "once.volume.json";
const MAX_SETTINGS_SIZE: u64 = 1024 * 1024;

pub struct RestoreMetadata {
    pub app: AppSettings,
    pub volume_keys: Keys,
}

pub async fn create(
    namespace: &Namespace,
    app: &Application,
    requested_path: &Path,
) -> Result<PathBuf, OnceError> {
    let filename = if requested_path.is_absolute() {
        requested_path.to_owned()
    } else {
        std::env::current_dir()?.join(requested_path)
    };
    let volume_name = format!("{}-app-{}", namespace.name, app.settings.name);
    let file = create_backup_file(&filename)?;
    let mut cleanup = BackupFileGuard::new(filename.clone());

    let _ = namespace
        .engine
        .ensure_volume(
            &volume_name,
            std::collections::HashMap::from([(
                ONCE_LABEL.to_owned(),
                serde_json::to_string(&app.settings.keys)?,
            )]),
        )
        .await?;
    let legacy_label = namespace
        .engine
        .volume_label(&volume_name, ONCE_LABEL)
        .await?
        .ok_or_else(|| OnceError::InvalidMetadata("application volume has no Once label".into()))?;
    let legacy_keys = serde_json::from_str::<Keys>(&legacy_label)?;

    let hook_exists = namespace
        .engine
        .container_path_exists(&app.container_id, "/hooks/pre-backup")
        .await?;
    let hook_succeeded = if hook_exists {
        namespace
            .engine
            .exec_capture(&app.container_id, &["/hooks/pre-backup".to_owned()])
            .await
            .is_ok_and(|(code, _)| code == 0)
    } else {
        false
    };
    let pause = app.running && !hook_succeeded;
    if pause {
        namespace.engine.pause_container(&app.container_id).await?;
    }

    let backup_result = write_archive(namespace, app, legacy_keys, file).await;
    let unpause_result = if pause {
        namespace.engine.unpause_container(&app.container_id).await
    } else {
        Ok(())
    };

    if let Err(error) = backup_result {
        if unpause_result.is_ok() {
            cleanup.remove();
        } else {
            cleanup.keep();
        }
        return Err(error);
    }
    if let Err(error) = unpause_result {
        cleanup.keep();
        return Err(OnceError::Docker(format!(
            "failed to unpause container after backup: {error}"
        )));
    }
    cleanup.keep();
    Ok(filename)
}

struct BackupFileGuard {
    path: PathBuf,
    keep: bool,
}

impl BackupFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, keep: false }
    }

    fn keep(&mut self) {
        self.keep = true;
    }

    fn remove(&mut self) {
        let _ = fs::remove_file(&self.path);
        self.keep = true;
    }
}

impl Drop for BackupFileGuard {
    fn drop(&mut self) {
        if !self.keep {
            let _ = fs::remove_file(&self.path);
        }
    }
}

async fn write_archive(
    namespace: &Namespace,
    app: &Application,
    volume_keys: Keys,
    file: File,
) -> Result<(), OnceError> {
    let mut storage_tar = tempfile::tempfile()?;
    namespace
        .engine
        .download_container_path(&app.container_id, "/storage", &mut storage_tar)
        .await?;
    storage_tar.seek(SeekFrom::Start(0))?;

    let encoder = GzEncoder::new(file, Compression::default());
    let mut archive = Builder::new(encoder);
    append_json(&mut archive, APP_SETTINGS_ENTRY, &app.settings)?;
    append_json(&mut archive, VOLUME_SETTINGS_ENTRY, &volume_keys)?;
    append_storage_entries(&mut archive, storage_tar)?;
    let encoder = archive.into_inner()?;
    encoder.finish()?;
    Ok(())
}

pub fn read_metadata(path: &Path) -> Result<RestoreMetadata, OnceError> {
    let file = open_archive("opening restore archive", path)?;
    let mut archive = Archive::new(GzDecoder::new(file));
    let mut app_settings = None;
    let mut volume_keys = None;

    for entry in archive.entries()? {
        let mut entry = entry?;
        let path = entry.path()?.into_owned();
        let destination = match path.to_str() {
            Some(APP_SETTINGS_ENTRY) => &mut app_settings,
            Some(VOLUME_SETTINGS_ENTRY) => &mut volume_keys,
            _ => continue,
        };
        if entry.size() > MAX_SETTINGS_SIZE {
            return Err(OnceError::InvalidBackup(format!(
                "metadata entry {} is too large",
                path.display()
            )));
        }
        let mut contents = Vec::with_capacity(usize::try_from(entry.size()).unwrap_or_default());
        entry.read_to_end(&mut contents)?;
        *destination = Some(contents);
        if app_settings.is_some() && volume_keys.is_some() {
            break;
        }
    }

    let app: AppSettings = app_settings
        .ok_or_else(|| OnceError::InvalidBackup("missing application metadata".into()))
        .and_then(|bytes| {
            serde_json::from_slice(&bytes)
                .map_err(|error| OnceError::InvalidBackup(format!("parsing app settings: {error}")))
        })?;
    let volume_keys: Keys = volume_keys
        .ok_or_else(|| OnceError::InvalidBackup("missing volume metadata".into()))
        .and_then(|bytes| {
            serde_json::from_slice(&bytes).map_err(|error| {
                OnceError::InvalidBackup(format!("parsing volume settings: {error}"))
            })
        })?;

    if app.image.is_empty() || app.host.is_empty() {
        return Err(OnceError::InvalidBackup(
            "application image and host are required".into(),
        ));
    }
    Ok(RestoreMetadata { app, volume_keys })
}

pub fn data_archive(path: &Path) -> Result<File, OnceError> {
    let file = open_archive("reading restore archive", path)?;
    let mut source = Archive::new(GzDecoder::new(file));
    let mut temporary = tempfile::tempfile()?;
    {
        let mut destination = Builder::new(&mut temporary);
        for entry in source.entries()? {
            let mut entry = entry?;
            let entry_path = entry.path()?.into_owned();
            let Some(path) = entry_path.to_str() else {
                return Err(OnceError::InvalidBackup("non-UTF8 archive path".into()));
            };
            if path != "data" && !path.starts_with("data/") {
                continue;
            }
            validate_data_entry(path, entry.header())?;
            let mut header = entry.header().clone();
            header.set_cksum();
            destination.append(&header, &mut entry)?;
        }
        destination.finish()?;
    }
    temporary.seek(SeekFrom::Start(0))?;
    Ok(temporary)
}

fn create_backup_file(path: &Path) -> Result<File, OnceError> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|error| {
            let suggestion = match error.kind() {
                std::io::ErrorKind::AlreadyExists => {
                    Some("choose a new destination; backups never overwrite existing files")
                }
                std::io::ErrorKind::NotFound => {
                    Some("create the parent directory or choose an existing directory")
                }
                std::io::ErrorKind::PermissionDenied => {
                    Some("check that you have permission to write to the destination")
                }
                _ => None,
            };
            let context = ContextError::new(
                format!("creating backup archive at `{}`", path.display()),
                error,
            );
            let context = match suggestion {
                Some(suggestion) => context.with_suggestion(suggestion),
                None => context,
            };
            OnceError::Context(context)
        })
}

fn open_archive(action: &str, path: &Path) -> Result<File, OnceError> {
    File::open(path).map_err(|error| {
        let suggestion = match error.kind() {
            std::io::ErrorKind::NotFound => {
                Some("check that the archive exists and that the path is correct")
            }
            std::io::ErrorKind::PermissionDenied => {
                Some("check that you have permission to read the archive")
            }
            _ => None,
        };
        let context = ContextError::new(format!("{action} `{}`", path.display()), error);
        let context = match suggestion {
            Some(suggestion) => context.with_suggestion(suggestion),
            None => context,
        };
        OnceError::Context(context)
    })
}

pub fn trim_old_backups(app_name: &str, directory: &Path) -> Result<(), OnceError> {
    let entries = fs::read_dir(directory)?;
    let cutoff = time::OffsetDateTime::now_utc() - time::Duration::days(30);
    for entry in entries {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        let filename = entry.file_name();
        let filename = filename.to_string_lossy();
        let Some(timestamp) = parse_backup_timestamp(app_name, &filename) else {
            continue;
        };
        if timestamp < cutoff {
            fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}

fn parse_backup_timestamp(app_name: &str, filename: &str) -> Option<time::OffsetDateTime> {
    let middle = filename
        .strip_prefix(&format!("{app_name}-"))?
        .strip_suffix(".tar.gz")?;
    if middle.len() != 15 || middle.as_bytes()[8] != b'-' {
        return None;
    }
    let year = middle[0..4].parse::<i32>().ok()?;
    let month = middle[4..6].parse::<u8>().ok()?;
    let day = middle[6..8].parse::<u8>().ok()?;
    let hour = middle[9..11].parse::<u8>().ok()?;
    let minute = middle[11..13].parse::<u8>().ok()?;
    let second = middle[13..15].parse::<u8>().ok()?;
    let date =
        time::Date::from_calendar_date(year, time::Month::try_from(month).ok()?, day).ok()?;
    let time = time::Time::from_hms(hour, minute, second).ok()?;
    Some(time::PrimitiveDateTime::new(date, time).assume_utc())
}

fn validate_data_entry(path: &str, header: &Header) -> Result<(), OnceError> {
    let path = Path::new(path);
    if path.is_absolute()
        || path
            .components()
            .any(|component| !matches!(component, Component::Normal(_) | Component::CurDir))
    {
        return Err(OnceError::InvalidBackup("unsafe data path".into()));
    }
    if header.entry_type().is_symlink() || header.entry_type().is_hard_link() {
        let target = header
            .link_name()?
            .ok_or_else(|| OnceError::InvalidBackup("archive link has no target".into()))?;
        if target.is_absolute()
            || target
                .components()
                .any(|component| !matches!(component, Component::Normal(_) | Component::CurDir))
        {
            return Err(OnceError::InvalidBackup(
                "archive link target escapes application storage".into(),
            ));
        }
    }
    Ok(())
}

fn append_json<T: serde::Serialize>(
    archive: &mut Builder<GzEncoder<File>>,
    name: &str,
    value: &T,
) -> Result<(), OnceError> {
    let data = serde_json::to_vec(value)?;
    let mut header = Header::new_gnu();
    header.set_size(data.len() as u64);
    header.set_mode(0o644);
    header.set_cksum();
    archive.append_data(&mut header, name, data.as_slice())?;
    Ok(())
}

fn append_storage_entries(
    archive: &mut Builder<GzEncoder<File>>,
    source: File,
) -> Result<(), OnceError> {
    let mut source = Archive::new(source);
    for entry in source.entries()? {
        let mut entry = entry?;
        let original_path = entry.path()?.into_owned();
        let relative = original_path.strip_prefix("storage").map_err(|_| {
            OnceError::InvalidBackup(format!(
                "unexpected Docker storage archive path {}",
                original_path.display()
            ))
        })?;
        if relative
            .components()
            .any(|component| !matches!(component, Component::Normal(_) | Component::CurDir))
        {
            return Err(OnceError::InvalidBackup(format!(
                "unsafe storage archive path {}",
                original_path.display()
            )));
        }
        let path = if relative.as_os_str().is_empty() {
            PathBuf::from("data")
        } else {
            Path::new("data").join(relative)
        };
        let mut header = entry.header().clone();
        header.set_path(path)?;
        header.set_cksum();
        archive.append(&header, &mut entry)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        io::{Read, Seek, SeekFrom, Write},
    };

    use flate2::{Compression, read::GzDecoder, write::GzEncoder};
    use tar::{Archive, Builder, Header};

    use crate::error::format_cli_error;

    use super::{
        APP_SETTINGS_ENTRY, VOLUME_SETTINGS_ENTRY, append_json, append_storage_entries,
        create_backup_file, read_metadata,
    };

    #[test]
    fn missing_restore_archive_reports_path_and_recovery_hint() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("missing.tar.gz");
        let Err(error) = read_metadata(&path) else {
            panic!("missing archive should not be readable");
        };

        let report = format_cli_error(&error);
        assert!(report.contains("opening restore archive"));
        assert!(report.contains(path.to_string_lossy().as_ref()));
        assert!(report.contains("Caused by: No such file or directory"));
        assert!(report.contains("Try: check that the archive exists and that the path is correct"));
    }

    #[test]
    fn existing_backup_destination_reports_path_and_never_overwrites() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("existing.tar.gz");
        fs::write(&path, "keep this file").unwrap();

        let error = create_backup_file(&path).unwrap_err();
        let report = format_cli_error(&error);

        assert!(report.contains("creating backup archive"));
        assert!(report.contains(path.to_string_lossy().as_ref()));
        assert!(report.contains("Caused by:"));
        assert!(
            report
                .contains("Try: choose a new destination; backups never overwrite existing files")
        );
        assert_eq!(fs::read_to_string(path).unwrap(), "keep this file");
    }

    #[test]
    fn creates_gzip_tar_with_once_metadata_names_and_storage_prefix() {
        let mut source_data = Vec::new();
        {
            let mut source = Builder::new(&mut source_data);
            append_source_file(&mut source, "storage", b"").unwrap();
            append_source_file(&mut source, "storage/db.sqlite3", b"database").unwrap();
            append_source_file(&mut source, "storage/uploads/file.txt", b"upload").unwrap();
            source.finish().unwrap();
        }
        let mut source_file = tempfile::tempfile().unwrap();
        source_file.write_all(&source_data).unwrap();
        source_file.seek(SeekFrom::Start(0)).unwrap();

        let destination = tempfile::tempfile().unwrap();
        let mut archive = Builder::new(GzEncoder::new(destination, Compression::default()));
        append_json(
            &mut archive,
            APP_SETTINGS_ENTRY,
            &serde_json::json!({"host":"books.test"}),
        )
        .unwrap();
        append_json(
            &mut archive,
            VOLUME_SETTINGS_ENTRY,
            &serde_json::json!({"secretKeyBase":"key"}),
        )
        .unwrap();
        append_storage_entries(&mut archive, source_file).unwrap();
        let encoder = archive.into_inner().unwrap();
        let mut compressed = encoder.finish().unwrap();
        compressed.seek(SeekFrom::Start(0)).unwrap();

        let mut archive = Archive::new(GzDecoder::new(compressed));
        let mut paths = Vec::new();
        let mut database = Vec::new();
        for entry in archive.entries().unwrap() {
            let mut entry = entry.unwrap();
            let path = entry.path().unwrap().to_string_lossy().into_owned();
            if path == "data/db.sqlite3" {
                entry.read_to_end(&mut database).unwrap();
            }
            paths.push(path);
        }
        assert_eq!(paths[0], APP_SETTINGS_ENTRY);
        assert_eq!(paths[1], VOLUME_SETTINGS_ENTRY);
        assert!(paths.contains(&"data".to_owned()));
        assert!(paths.contains(&"data/uploads/file.txt".to_owned()));
        assert_eq!(database, b"database");
    }

    #[test]
    fn rejects_storage_archive_path_traversal() {
        let mut source_data = Vec::new();
        {
            let mut source = Builder::new(&mut source_data);
            append_unsafe_source_entry(&mut source, "storage/../outside", b"bad").unwrap();
            source.finish().unwrap();
        }
        let mut source_file = tempfile::tempfile().unwrap();
        source_file.write_all(&source_data).unwrap();
        source_file.seek(SeekFrom::Start(0)).unwrap();

        let destination = tempfile::tempfile().unwrap();
        let mut archive = Builder::new(GzEncoder::new(destination, Compression::default()));
        assert!(append_storage_entries(&mut archive, source_file).is_err());
    }

    #[test]
    fn reads_once_app_and_volume_settings_from_archive() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let mut archive = Builder::new(GzEncoder::new(
            file.reopen().unwrap(),
            Compression::default(),
        ));
        append_json(
            &mut archive,
            APP_SETTINGS_ENTRY,
            &serde_json::json!({
                "name":"old-name",
                "image":"basecamp/writebook:latest",
                "host":"books.example.test",
                "keys":{"secretKeyBase":"app-key"}
            }),
        )
        .unwrap();
        append_json(
            &mut archive,
            VOLUME_SETTINGS_ENTRY,
            &serde_json::json!({"secretKeyBase":"legacy-key"}),
        )
        .unwrap();
        archive.into_inner().unwrap().finish().unwrap();

        let metadata = read_metadata(file.path()).unwrap();
        assert_eq!(metadata.app.name, "old-name");
        assert_eq!(metadata.app.host, "books.example.test");
        assert_eq!(metadata.volume_keys.secret_key_base, "legacy-key");
    }

    #[test]
    fn rejects_archive_without_volume_metadata() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let mut archive = Builder::new(GzEncoder::new(
            file.reopen().unwrap(),
            Compression::default(),
        ));
        append_json(
            &mut archive,
            APP_SETTINGS_ENTRY,
            &serde_json::json!({"image":"app:latest","host":"app.localhost"}),
        )
        .unwrap();
        archive.into_inner().unwrap().finish().unwrap();
        assert!(read_metadata(file.path()).is_err());
    }

    fn append_source_file<W: Write>(
        archive: &mut Builder<W>,
        path: &str,
        data: &[u8],
    ) -> std::io::Result<()> {
        let mut header = Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        archive.append_data(&mut header, path, data)
    }

    fn append_unsafe_source_entry<W: Write>(
        archive: &mut Builder<W>,
        path: &str,
        data: &[u8],
    ) -> std::io::Result<()> {
        let mut header = Header::new_gnu();
        header.as_mut_bytes()[..path.len()].copy_from_slice(path.as_bytes());
        header.set_size(data.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        archive.append(&header, data)
    }
}
