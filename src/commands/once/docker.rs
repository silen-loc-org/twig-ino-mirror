use std::{
    collections::HashMap,
    io::{IsTerminal, Write},
};

use bollard::{
    Docker,
    exec::{CreateExecOptions, StartExecOptions, StartExecResults},
    models::{ContainerCreateBody, NetworkCreateRequest, VolumeCreateRequest},
    query_parameters::{
        ContainerArchiveInfoOptionsBuilder, CreateContainerOptionsBuilder,
        CreateImageOptionsBuilder, DownloadFromContainerOptionsBuilder,
        ListContainersOptionsBuilder, ListNetworksOptionsBuilder, ListVolumesOptionsBuilder,
        LogsOptionsBuilder, UploadToContainerOptionsBuilder,
    },
};

use super::error::OnceError;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainerRecord {
    pub id: String,
    pub names: Vec<String>,
    pub state: String,
    pub created: i64,
    pub labels: HashMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapturedExec {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoundedLogs {
    pub output: String,
    pub truncated: bool,
}

pub struct DockerEngine {
    client: Docker,
}

impl DockerEngine {
    pub fn connect() -> Result<Self, OnceError> {
        let client = Docker::connect_with_local_defaults()
            .map_err(|error| OnceError::Docker(error.to_string()))?;
        Ok(Self { client })
    }

    pub async fn list_containers(&self) -> Result<Vec<ContainerRecord>, OnceError> {
        let options = ListContainersOptionsBuilder::default().all(true).build();
        let containers: Vec<bollard::models::ContainerSummary> =
            self.client.list_containers(Some(options)).await?;

        Ok(containers
            .into_iter()
            .map(|container| ContainerRecord {
                id: container.id.unwrap_or_default(),
                names: container.names.unwrap_or_default(),
                state: container
                    .state
                    .map(|state| state.to_string())
                    .unwrap_or_default(),
                created: container.created.unwrap_or_default(),
                labels: container.labels.unwrap_or_default(),
            })
            .collect())
    }

    pub async fn ensure_network(&self, name: &str) -> Result<(), OnceError> {
        let networks = self
            .client
            .list_networks(Some(ListNetworksOptionsBuilder::default().build()))
            .await?;
        if networks
            .iter()
            .any(|network| network.name.as_deref() == Some(name))
        {
            return Ok(());
        }
        self.client
            .create_network(NetworkCreateRequest {
                name: name.to_owned(),
                driver: Some("bridge".to_owned()),
                ..Default::default()
            })
            .await?;
        Ok(())
    }

    pub async fn remove_network(&self, name: &str) -> Result<(), OnceError> {
        match self.client.remove_network(name).await {
            Ok(())
            | Err(bollard::errors::Error::DockerResponseServerError {
                status_code: 404, ..
            }) => Ok(()),
            Err(error) => Err(OnceError::Docker(error.to_string())),
        }
    }

    pub async fn list_volume_names(&self) -> Result<Vec<String>, OnceError> {
        let volumes = self
            .client
            .list_volumes(Some(ListVolumesOptionsBuilder::default().build()))
            .await?;
        Ok(volumes
            .volumes
            .unwrap_or_default()
            .into_iter()
            .map(|volume| volume.name)
            .collect())
    }

    pub async fn volume_label(&self, name: &str, label: &str) -> Result<Option<String>, OnceError> {
        let volume = self.client.inspect_volume(name).await?;
        Ok(volume.labels.get(label).cloned())
    }

    pub async fn container_path_exists(
        &self,
        container_id: &str,
        path: &str,
    ) -> Result<bool, OnceError> {
        let options = ContainerArchiveInfoOptionsBuilder::default()
            .path(path)
            .build();
        match self
            .client
            .get_container_archive_info(container_id, Some(options))
            .await
        {
            Ok(_) => Ok(true),
            Err(bollard::errors::Error::DockerResponseServerError {
                status_code: 404, ..
            }) => Ok(false),
            Err(error) => Err(OnceError::Docker(error.to_string())),
        }
    }

    pub async fn download_container_path(
        &self,
        container_id: &str,
        path: &str,
        destination: &mut impl Write,
    ) -> Result<(), OnceError> {
        use futures_util::StreamExt;
        let options = DownloadFromContainerOptionsBuilder::default()
            .path(path)
            .build();
        let mut stream = self
            .client
            .download_from_container(container_id, Some(options));
        while let Some(chunk) = stream.next().await {
            destination
                .write_all(&chunk?)
                .map_err(|error| OnceError::Io(error.to_string()))?;
        }
        Ok(())
    }

    pub async fn upload_archive_to_container(
        &self,
        container_id: &str,
        destination: &str,
        archive: std::fs::File,
    ) -> Result<(), OnceError> {
        let options = UploadToContainerOptionsBuilder::default()
            .path(destination)
            .build();
        let archive = tokio::fs::File::from_std(archive);
        let body = bollard::body_try_stream(tokio_util::io::ReaderStream::new(archive));
        self.client
            .upload_to_container(container_id, Some(options), body)
            .await?;
        Ok(())
    }

    pub async fn pause_container(&self, container_id: &str) -> Result<(), OnceError> {
        self.client.pause_container(container_id).await?;
        Ok(())
    }

    pub async fn unpause_container(&self, container_id: &str) -> Result<(), OnceError> {
        self.client.unpause_container(container_id).await?;
        Ok(())
    }

    pub async fn ensure_volume(
        &self,
        name: &str,
        labels: HashMap<String, String>,
    ) -> Result<bool, OnceError> {
        match self.client.inspect_volume(name).await {
            Ok(_) => Ok(false),
            Err(bollard::errors::Error::DockerResponseServerError {
                status_code: 404, ..
            }) => {
                self.client
                    .create_volume(VolumeCreateRequest {
                        name: Some(name.to_owned()),
                        labels: Some(labels),
                        ..Default::default()
                    })
                    .await?;
                Ok(true)
            }
            Err(error) => Err(OnceError::Docker(error.to_string())),
        }
    }

    pub async fn create_container(
        &self,
        name: &str,
        config: ContainerCreateBody,
    ) -> Result<String, OnceError> {
        let options = CreateContainerOptionsBuilder::default().name(name).build();
        let response = self.client.create_container(Some(options), config).await?;
        Ok(response.id)
    }

    pub async fn pull_image(&self, image: &str) -> Result<(), OnceError> {
        self.pull_image_with_credentials(image, None).await
    }

    pub async fn pull_image_with_credentials(
        &self,
        image: &str,
        registry: Option<&super::model::RegistrySettings>,
    ) -> Result<(), OnceError> {
        use futures_util::StreamExt;
        let options = CreateImageOptionsBuilder::default()
            .from_image(image)
            .build();
        let credentials = registry.map(|registry| bollard::auth::DockerCredentials {
            username: Some(registry.username.clone()),
            password: Some(registry.password.clone()),
            serveraddress: Some(registry.host.clone()),
            ..Default::default()
        });
        let mut stream = self.client.create_image(Some(options), None, credentials);
        while let Some(result) = stream.next().await {
            result?;
        }
        Ok(())
    }

    pub async fn image_id(&self, image: &str) -> Result<String, OnceError> {
        let image_reference = image;
        let image = self.client.inspect_image(image_reference).await?;
        image.id.ok_or_else(|| {
            OnceError::Docker(format!(
                "Docker returned no ID for image {image_reference:?}"
            ))
        })
    }

    pub async fn image_exists(&self, image: &str) -> Result<bool, OnceError> {
        match self.client.inspect_image(image).await {
            Ok(_) => Ok(true),
            Err(bollard::errors::Error::DockerResponseServerError {
                status_code: 404, ..
            }) => Ok(false),
            Err(error) => Err(OnceError::Docker(error.to_string())),
        }
    }

    pub async fn container_image_id(&self, container_id: &str) -> Result<String, OnceError> {
        let container = self.client.inspect_container(container_id, None).await?;
        container
            .image
            .ok_or_else(|| OnceError::Docker("Docker returned no container image ID".into()))
    }

    pub async fn container_environment(
        &self,
        container_id: &str,
    ) -> Result<Vec<String>, OnceError> {
        let container = self.client.inspect_container(container_id, None).await?;
        Ok(container
            .config
            .and_then(|config| config.env)
            .unwrap_or_default())
    }

    pub async fn start_container(&self, container_id: &str) -> Result<(), OnceError> {
        self.client.start_container(container_id, None).await?;
        Ok(())
    }

    pub async fn stop_container(&self, container_id: &str) -> Result<(), OnceError> {
        self.client.stop_container(container_id, None).await?;
        Ok(())
    }

    pub async fn remove_container(&self, container_id: &str) -> Result<(), OnceError> {
        self.client
            .remove_container(
                container_id,
                Some(
                    bollard::query_parameters::RemoveContainerOptionsBuilder::default()
                        .force(true)
                        .build(),
                ),
            )
            .await?;
        Ok(())
    }

    pub async fn remove_volume(&self, volume_name: &str) -> Result<(), OnceError> {
        self.client
            .remove_volume(
                volume_name,
                Some(
                    bollard::query_parameters::RemoveVolumeOptionsBuilder::default()
                        .force(true)
                        .build(),
                ),
            )
            .await?;
        Ok(())
    }

    pub async fn exec(&self, container_id: &str, command: &[String]) -> Result<i32, OnceError> {
        use futures_util::StreamExt;
        let tty = std::io::stdin().is_terminal() && std::io::stdout().is_terminal();
        if tty {
            crossterm::terminal::enable_raw_mode()
                .map_err(|error| OnceError::Io(format!("setting terminal raw mode: {error}")))?;
        }
        let _raw_terminal = RawTerminal(tty);
        let exec = self
            .client
            .create_exec(
                container_id,
                CreateExecOptions::<String> {
                    cmd: Some(command.to_vec()),
                    attach_stdin: Some(true),
                    attach_stdout: Some(true),
                    attach_stderr: Some(true),
                    tty: Some(tty),
                    ..Default::default()
                },
            )
            .await?;
        let response = self
            .client
            .start_exec(
                &exec.id,
                Some(StartExecOptions {
                    detach: false,
                    tty,
                    output_capacity: None,
                }),
            )
            .await?;

        if tty {
            resize_exec(&self.client, &exec.id).await;
        }

        if let StartExecResults::Attached {
            mut output,
            mut input,
        } = response
        {
            let input_task = tokio::spawn(async move {
                let mut stdin = tokio::io::stdin();
                let _ = tokio::io::copy(&mut stdin, &mut input).await;
            });
            let resize_task = if tty {
                Some(spawn_resize_monitor(self.client.clone(), exec.id.clone()))
            } else {
                None
            };

            let output_result = async {
                while let Some(result) = output.next().await {
                    match result? {
                        bollard::container::LogOutput::StdErr { message } if !tty => {
                            std::io::stderr()
                                .write_all(&message)
                                .map_err(|error| OnceError::Io(error.to_string()))?;
                        }
                        bollard::container::LogOutput::StdOut { message }
                        | bollard::container::LogOutput::Console { message }
                        | bollard::container::LogOutput::StdIn { message }
                        | bollard::container::LogOutput::StdErr { message } => {
                            std::io::stdout()
                                .write_all(&message)
                                .map_err(|error| OnceError::Io(error.to_string()))?;
                        }
                    }
                }
                Ok::<(), OnceError>(())
            }
            .await;
            input_task.abort();
            if let Some(resize_task) = resize_task {
                resize_task.abort();
            }
            output_result?;
        }

        let inspect = self.client.inspect_exec(&exec.id).await?;
        Ok(inspect
            .exit_code
            .unwrap_or_default()
            .try_into()
            .unwrap_or(i32::MAX))
    }

    pub async fn exec_capture(
        &self,
        container_id: &str,
        command: &[String],
    ) -> Result<(i32, String), OnceError> {
        let exec = self
            .client
            .create_exec(
                container_id,
                CreateExecOptions::<String> {
                    cmd: Some(command.to_vec()),
                    attach_stdout: Some(true),
                    attach_stderr: Some(true),
                    ..Default::default()
                },
            )
            .await?;
        let response = self
            .client
            .start_exec(
                &exec.id,
                Some(StartExecOptions {
                    detach: false,
                    tty: false,
                    output_capacity: None,
                }),
            )
            .await?;
        let mut text = String::new();
        if let StartExecResults::Attached { mut output, .. } = response {
            use futures_util::StreamExt;
            while let Some(result) = output.next().await {
                text.push_str(&result?.to_string());
            }
        }
        let inspect = self.client.inspect_exec(&exec.id).await?;
        Ok((
            inspect
                .exit_code
                .unwrap_or_default()
                .try_into()
                .unwrap_or(i32::MAX),
            text,
        ))
    }

    pub async fn exec_capture_bounded(
        &self,
        container_id: &str,
        command: &[String],
        max_bytes: usize,
    ) -> Result<CapturedExec, OnceError> {
        let exec = self
            .client
            .create_exec(
                container_id,
                CreateExecOptions::<String> {
                    cmd: Some(command.to_vec()),
                    attach_stdout: Some(true),
                    attach_stderr: Some(true),
                    tty: Some(false),
                    ..Default::default()
                },
            )
            .await?;
        let response = self
            .client
            .start_exec(
                &exec.id,
                Some(StartExecOptions {
                    detach: false,
                    tty: false,
                    output_capacity: None,
                }),
            )
            .await?;

        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let mut remaining = max_bytes;
        let mut truncated = false;
        if let StartExecResults::Attached { mut output, .. } = response {
            use futures_util::StreamExt;
            while let Some(result) = output.next().await {
                let log = result?;
                let (destination, message) = match log {
                    bollard::container::LogOutput::StdOut { message }
                    | bollard::container::LogOutput::Console { message } => (&mut stdout, message),
                    bollard::container::LogOutput::StdErr { message } => (&mut stderr, message),
                    bollard::container::LogOutput::StdIn { .. } => continue,
                };
                append_capped(destination, &message, &mut remaining, &mut truncated);
                if remaining == 0 && truncated {
                    break;
                }
            }
        }

        let inspect = self.client.inspect_exec(&exec.id).await?;
        let exit_code = inspect
            .exit_code
            .unwrap_or_default()
            .try_into()
            .unwrap_or(i32::MAX);
        Ok(CapturedExec {
            exit_code,
            stdout: String::from_utf8_lossy(&stdout).into_owned(),
            stderr: String::from_utf8_lossy(&stderr).into_owned(),
            truncated,
        })
    }

    /// Reads the last `tail` lines. With `timestamps`, each line starts with
    /// its RFC 3339 time and a space, as Docker writes it.
    pub async fn logs_bounded(
        &self,
        container_id: &str,
        tail: u16,
        timestamps: bool,
        max_bytes: usize,
    ) -> Result<BoundedLogs, OnceError> {
        use futures_util::StreamExt;

        let tail = tail.max(1).to_string();
        let options = LogsOptionsBuilder::default()
            .follow(false)
            .stdout(true)
            .stderr(true)
            .timestamps(timestamps)
            .tail(&tail)
            .build();
        let mut stream = self.client.logs(container_id, Some(options));
        let mut output = Vec::new();
        let mut remaining = max_bytes;
        let mut truncated = false;
        while let Some(result) = stream.next().await {
            let message = match result? {
                bollard::container::LogOutput::StdOut { message }
                | bollard::container::LogOutput::StdErr { message }
                | bollard::container::LogOutput::Console { message } => message,
                bollard::container::LogOutput::StdIn { .. } => continue,
            };
            append_capped(&mut output, &message, &mut remaining, &mut truncated);
            if remaining == 0 && truncated {
                break;
            }
        }
        Ok(BoundedLogs {
            output: String::from_utf8_lossy(&output).into_owned(),
            truncated,
        })
    }
}

fn append_capped(
    destination: &mut Vec<u8>,
    message: &[u8],
    remaining: &mut usize,
    truncated: &mut bool,
) {
    let length = message.len().min(*remaining);
    destination.extend_from_slice(&message[..length]);
    *remaining -= length;
    if length < message.len() {
        *truncated = true;
    }
}

struct RawTerminal(bool);

impl Drop for RawTerminal {
    fn drop(&mut self) {
        if self.0 {
            let _ = crossterm::terminal::disable_raw_mode();
        }
    }
}

async fn resize_exec(client: &Docker, exec_id: &str) {
    if let Ok((width, height)) = crossterm::terminal::size() {
        let options = bollard::query_parameters::ResizeExecOptionsBuilder::default()
            .w(i32::from(width))
            .h(i32::from(height))
            .build();
        let _ = client.resize_exec(exec_id, options).await;
    }
}

fn spawn_resize_monitor(client: Docker, exec_id: String) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        #[cfg(unix)]
        {
            let Ok(mut resize_signal) =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::window_change())
            else {
                return;
            };
            while resize_signal.recv().await.is_some() {
                resize_exec(&client, &exec_id).await;
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::append_capped;

    #[test]
    fn output_capture_caps_bytes_and_tracks_truncation() {
        let mut output = Vec::new();
        let mut remaining = 5;
        let mut truncated = false;

        append_capped(&mut output, b"abc", &mut remaining, &mut truncated);
        append_capped(&mut output, b"def", &mut remaining, &mut truncated);

        assert_eq!(output, b"abcde");
        assert_eq!(remaining, 0);
        assert!(truncated);
    }
}
