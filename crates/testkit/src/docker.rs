//! Containers on a runtime of their own: the Docker client of `testcontainers` must stay on the
//! runtime it was made on, while every `#[tokio::test]` brings its own runtime. A test awaits
//! [`on_docker`], which runs the work there.

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, LazyLock};
use std::time::Duration;
use testcontainers::bollard::models::{HostConfig, PortBinding};
use testcontainers::core::{CmdWaitFor, ExecCommand};
use testcontainers::runners::AsyncRunner;
use testcontainers::{ContainerAsync, ContainerRequest, GenericImage, ImageExt};
use tokio::runtime::Runtime;

/// Label of every container the testkit starts; `scripts/integration.sh` removes containers
/// with it that a test run left behind (shared containers live until the process ends).
pub const LABEL: &str = "org.fuchss.hermod.testkit";

/// Value of [`LABEL`]: `HERMOD_TESTKIT_RUN` if set, else `1`. `scripts/integration.sh` sets one
/// per run, so its cleanup spares the containers of runs beside it on the same Docker.
fn run_id() -> String {
    std::env::var("HERMOD_TESTKIT_RUN").unwrap_or_else(|_| "1".to_owned())
}

/// How long a server may take to start.
const STARTUP_TIMEOUT: Duration = Duration::from_mins(5);

static DOCKER: LazyLock<Runtime> = LazyLock::new(|| {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name("testkit-docker")
        .enable_all()
        .build()
        .expect("runtime for the Docker client")
});

/// Runs `work` on the Docker runtime and waits for it.
pub async fn on_docker<F>(work: F) -> F::Output
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    match DOCKER.spawn(work).await {
        Ok(output) => output,
        Err(error) => std::panic::resume_unwind(error.into_panic()),
    }
}

/// Like [`on_docker`] for work that is not `Send` (it runs on a blocking thread of the Docker
/// runtime): `make` creates it there.
async fn on_docker_blocking<M, F>(make: M) -> F::Output
where
    M: FnOnce() -> F + Send + 'static,
    F: Future,
    F::Output: Send + 'static,
{
    let handle = DOCKER.handle().clone();
    match DOCKER.spawn_blocking(move || handle.block_on(make())).await {
        Ok(output) => output,
        Err(error) => std::panic::resume_unwind(error.into_panic()),
    }
}

/// Removes the container once nobody else holds it.
async fn remove(container: Arc<ContainerAsync<GenericImage>>) {
    if let Ok(container) = Arc::try_unwrap(container) {
        on_docker(async move {
            if let Err(error) = container.rm().await {
                panic!("remove container: {error}");
            }
        })
        .await;
    }
}

/// A started container. Drop it (or better, await [`Container::remove`]) to remove it;
/// shared containers in a `static` live until the test process ends and are removed by
/// `scripts/integration.sh`.
pub struct Container {
    inner: Option<Arc<ContainerAsync<GenericImage>>>,
}

impl Container {
    /// Starts `request` with `ports` published on 127.0.0.1 only (random host ports).
    pub async fn start(request: ContainerRequest<GenericImage>, ports: &[u16]) -> Self {
        let bindings: HashMap<String, Option<Vec<PortBinding>>> = ports
            .iter()
            .map(|port| {
                let binding = PortBinding {
                    host_ip: Some("127.0.0.1".to_owned()),
                    host_port: Some(String::new()),
                };
                (format!("{port}/tcp"), Some(vec![binding]))
            })
            .collect();
        let request = request
            .with_label(LABEL, run_id())
            .with_startup_timeout(STARTUP_TIMEOUT)
            .with_host_config_modifier(move |config: &mut HostConfig| {
                config.publish_all_ports = Some(false);
                config.port_bindings = Some(bindings.clone());
            });
        let descriptor = request.descriptor();
        let inner = on_docker(async move { request.start().await })
            .await
            .unwrap_or_else(|error| panic!("start {descriptor}: {error}"));
        Self {
            inner: Some(Arc::new(inner)),
        }
    }

    /// Stops and removes the container, and waits until it is gone.
    pub async fn remove(mut self) {
        if let Some(inner) = self.inner.take() {
            remove(inner).await;
        }
    }

    /// Stops the container and starts it again (same host ports, the data is kept).
    pub async fn restart(&self) {
        let container = self.handle();
        on_docker(async move {
            container.stop().await.expect("stop container");
            container.start().await.expect("start container");
        })
        .await;
    }

    /// The host port (on 127.0.0.1) of the container's TCP `port`.
    pub async fn port(&self, port: u16) -> u16 {
        let container = self.handle();
        on_docker(async move { container.get_host_port_ipv4(port).await })
            .await
            .unwrap_or_else(|error| panic!("host port of {port}: {error}"))
    }

    /// Runs `command` in the container with `env`; panics unless it exits with 0. Returns
    /// its standard output.
    pub async fn exec_with_env(&self, command: &[&str], env: &[(&str, &str)]) -> String {
        let argv: Vec<String> = command.iter().map(ToString::to_string).collect();
        let env: Vec<(String, String)> = env
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect();
        let container = self.handle();
        let shown = argv.first().cloned().unwrap_or_default();
        let (code, stdout, stderr) = on_docker_blocking(move || async move {
            let exec = ExecCommand::new(argv)
                .with_env_vars(env)
                .with_cmd_ready_condition(CmdWaitFor::exit());
            let mut result = container.exec(exec).await.expect("exec");
            let stdout = result.stdout_to_vec().await.expect("stdout");
            let stderr = result.stderr_to_vec().await.expect("stderr");
            (result.exit_code().await.expect("exit code"), stdout, stderr)
        })
        .await;
        assert_eq!(
            code,
            Some(0),
            "{shown} failed: {}",
            String::from_utf8_lossy(&stderr)
        );
        String::from_utf8_lossy(&stdout).into_owned()
    }

    /// Runs `command` in the container; see [`Self::exec_with_env`].
    pub async fn exec(&self, command: &[&str]) -> String {
        self.exec_with_env(command, &[]).await
    }

    /// Runs `script` with `sh -c`; `arguments` are its `$1`, `$2`, ... (never quoted into the
    /// script itself).
    pub async fn shell(&self, script: &str, arguments: &[&str]) -> String {
        let mut command = vec!["sh", "-c", script, "sh"];
        command.extend_from_slice(arguments);
        self.exec(&command).await
    }

    fn handle(&self) -> Arc<ContainerAsync<GenericImage>> {
        Arc::clone(self.inner.as_ref().expect("container not removed"))
    }
}

impl Drop for Container {
    fn drop(&mut self) {
        // The removal must run on the Docker runtime; nobody waits for it here.
        if let Some(inner) = self.inner.take() {
            drop(DOCKER.spawn(remove(inner)));
        }
    }
}
