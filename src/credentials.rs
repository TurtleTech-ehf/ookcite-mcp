use std::fmt;
use std::future::Future;
use std::io::Write as _;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Mutex;
use std::time::Duration;

use secrecy::{ExposeSecret as _, SecretString};

#[derive(Clone, PartialEq, Eq)]
pub enum CredentialReference {
    Platform { service: String, account: String },
    Command { retrieve_command: String },
    File { path: PathBuf },
}

impl CredentialReference {
    pub fn config_env(&self) -> Vec<(String, String)> {
        match self {
            Self::Platform { service, account } => vec![
                ("OOKCITE_CREDENTIAL_STORE".into(), "platform".into()),
                ("OOKCITE_CREDENTIAL_SERVICE".into(), service.clone()),
                ("OOKCITE_CREDENTIAL_ACCOUNT".into(), account.clone()),
            ],
            Self::Command { retrieve_command } => {
                vec![("OOKCITE_API_KEY_COMMAND".into(), retrieve_command.clone())]
            }
            Self::File { path } => vec![(
                "OOKCITE_API_KEY_FILE".into(),
                path.to_string_lossy().into_owned(),
            )],
        }
    }
}

impl fmt::Debug for CredentialReference {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Platform { service, account } => formatter
                .debug_struct("Platform")
                .field("service", service)
                .field("account", account)
                .finish(),
            Self::Command { .. } => formatter
                .debug_struct("Command")
                .field("retrieve_command", &"[configured]")
                .finish(),
            Self::File { path } => formatter.debug_struct("File").field("path", path).finish(),
        }
    }
}

pub trait CredentialSink {
    fn store(&self, secret: &SecretString) -> anyhow::Result<CredentialReference>;

    fn cleanup(&self, _reference: &CredentialReference) -> anyhow::Result<()> {
        Ok(())
    }
}

pub trait KeyringBackend {
    fn get_password(&self, service: &str, account: &str) -> anyhow::Result<Option<SecretString>>;
    fn set_password(
        &self,
        service: &str,
        account: &str,
        secret: &SecretString,
    ) -> anyhow::Result<()>;
    fn delete_password(&self, service: &str, account: &str) -> anyhow::Result<()>;
}

pub struct SystemKeyring;

impl KeyringBackend for SystemKeyring {
    fn get_password(&self, service: &str, account: &str) -> anyhow::Result<Option<SecretString>> {
        let entry = keyring::Entry::new(service, account)
            .map_err(|_| anyhow::anyhow!("platform credential store is unavailable"))?;
        match entry.get_password() {
            Ok(password) => Ok(Some(SecretString::new(password))),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(_) => anyhow::bail!("platform credential could not be read"),
        }
    }

    fn set_password(
        &self,
        service: &str,
        account: &str,
        secret: &SecretString,
    ) -> anyhow::Result<()> {
        keyring::Entry::new(service, account)
            .and_then(|entry| entry.set_password(secret.expose_secret()))
            .map_err(|_| anyhow::anyhow!("platform credential could not be stored"))
    }

    fn delete_password(&self, service: &str, account: &str) -> anyhow::Result<()> {
        let entry = keyring::Entry::new(service, account)
            .map_err(|_| anyhow::anyhow!("platform credential store is unavailable"))?;
        match entry.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(_) => anyhow::bail!("platform credential could not be removed"),
        }
    }
}

enum PlatformRollback {
    Delete,
    Restore(SecretString),
}

pub struct PlatformCredentialSink<'a, B: KeyringBackend> {
    backend: &'a B,
    service: String,
    account: String,
    replace: bool,
    rollback: Mutex<Option<PlatformRollback>>,
}

impl<'a, B: KeyringBackend> PlatformCredentialSink<'a, B> {
    pub fn new(backend: &'a B, service: impl Into<String>, account: impl Into<String>) -> Self {
        Self {
            backend,
            service: service.into(),
            account: account.into(),
            replace: false,
            rollback: Mutex::new(None),
        }
    }

    pub fn allow_replace(mut self, replace: bool) -> Self {
        self.replace = replace;
        self
    }
}

impl<B: KeyringBackend> CredentialSink for PlatformCredentialSink<'_, B> {
    fn store(&self, secret: &SecretString) -> anyhow::Result<CredentialReference> {
        let mut rollback = self
            .rollback
            .lock()
            .map_err(|_| anyhow::anyhow!("platform credential transaction is unavailable"))?;
        if rollback.is_some() {
            anyhow::bail!("platform credential transaction is already active")
        }
        let existing = self.backend.get_password(&self.service, &self.account)?;
        if existing.is_some() && !self.replace {
            anyhow::bail!("platform credential already exists; use explicit replacement")
        }
        self.backend
            .set_password(&self.service, &self.account, secret)?;
        *rollback = Some(match existing {
            Some(value) => PlatformRollback::Restore(value),
            None => PlatformRollback::Delete,
        });
        Ok(CredentialReference::Platform {
            service: self.service.clone(),
            account: self.account.clone(),
        })
    }

    fn cleanup(&self, reference: &CredentialReference) -> anyhow::Result<()> {
        if reference
            != &(CredentialReference::Platform {
                service: self.service.clone(),
                account: self.account.clone(),
            })
        {
            anyhow::bail!("credential reference does not belong to this sink")
        }
        let mut rollback = self
            .rollback
            .lock()
            .map_err(|_| anyhow::anyhow!("platform credential transaction is unavailable"))?;
        match rollback.as_ref() {
            Some(PlatformRollback::Delete) => {
                self.backend.delete_password(&self.service, &self.account)?
            }
            Some(PlatformRollback::Restore(value)) => {
                self.backend
                    .set_password(&self.service, &self.account, value)?
            }
            None => return Ok(()),
        }
        *rollback = None;
        Ok(())
    }
}

pub struct StoreCommandSink {
    pub command: Vec<String>,
    pub retrieve_command: String,
}

impl CredentialSink for StoreCommandSink {
    fn store(&self, secret: &SecretString) -> anyhow::Result<CredentialReference> {
        let (program, arguments) = self
            .command
            .split_first()
            .ok_or_else(|| anyhow::anyhow!("store command is empty"))?;
        let mut child = std::process::Command::new(program)
            .args(arguments)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| anyhow::anyhow!("store command has no standard input"))?;
        stdin.write_all(secret.expose_secret().as_bytes())?;
        stdin.write_all(b"\n")?;
        drop(stdin);
        let status = child.wait()?;
        if !status.success() {
            anyhow::bail!("store command failed")
        }
        Ok(CredentialReference::Command {
            retrieve_command: self.retrieve_command.clone(),
        })
    }
}

pub struct ProtectedFileSink {
    path: PathBuf,
    created: Mutex<Option<CreatedFile>>,
}

#[derive(Clone, Copy)]
struct CreatedFile {
    #[cfg(unix)]
    device: u64,
    #[cfg(unix)]
    inode: u64,
}

impl ProtectedFileSink {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            created: Mutex::new(None),
        }
    }
}

impl CredentialSink for ProtectedFileSink {
    fn store(&self, secret: &SecretString) -> anyhow::Result<CredentialReference> {
        #[cfg(unix)]
        let mut file = {
            use std::os::unix::fs::OpenOptionsExt as _;
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&self.path)?
        };
        #[cfg(not(unix))]
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&self.path)?;

        writeln!(file, "{}", secret.expose_secret())?;
        file.sync_all()?;
        let metadata = file.metadata()?;
        #[cfg(unix)]
        let created = {
            use std::os::unix::fs::MetadataExt as _;
            CreatedFile {
                device: metadata.dev(),
                inode: metadata.ino(),
            }
        };
        #[cfg(not(unix))]
        let created = {
            let _ = metadata;
            CreatedFile {}
        };
        *self
            .created
            .lock()
            .map_err(|_| anyhow::anyhow!("credential file transaction is unavailable"))? =
            Some(created);
        Ok(CredentialReference::File {
            path: self.path.clone(),
        })
    }

    fn cleanup(&self, reference: &CredentialReference) -> anyhow::Result<()> {
        if reference
            != &(CredentialReference::File {
                path: self.path.clone(),
            })
        {
            anyhow::bail!("credential reference does not belong to this sink")
        }
        let mut created = self
            .created
            .lock()
            .map_err(|_| anyhow::anyhow!("credential file transaction is unavailable"))?;
        let Some(expected) = created.as_ref() else {
            return Ok(());
        };
        let metadata = std::fs::metadata(&self.path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            if metadata.dev() != expected.device || metadata.ino() != expected.inode {
                anyhow::bail!("credential file changed during setup")
            }
        }
        #[cfg(not(unix))]
        let _ = (metadata, expected);
        std::fs::remove_file(&self.path)?;
        *created = None;
        Ok(())
    }
}

pub struct CredentialConfig {
    pub api_key: Option<SecretString>,
    pub command: Option<String>,
    pub file: Option<PathBuf>,
    pub platform: Option<(String, String)>,
    pub command_timeout: Duration,
}

impl CredentialConfig {
    pub fn from_environment() -> Self {
        Self::from_lookup(|name| std::env::var(name).ok())
    }

    pub fn from_lookup(mut lookup: impl FnMut(&str) -> Option<String>) -> Self {
        let value = |value: Option<String>| value.filter(|value| !value.trim().is_empty());
        let api_key = value(lookup("OOKCITE_API_KEY")).map(SecretString::new);
        let command = value(lookup("OOKCITE_API_KEY_COMMAND"));
        let file = value(lookup("OOKCITE_API_KEY_FILE")).map(PathBuf::from);
        let platform = value(lookup("OOKCITE_CREDENTIAL_STORE"))
            .filter(|store| store.eq_ignore_ascii_case("platform"))
            .map(|_| {
                (
                    value(lookup("OOKCITE_CREDENTIAL_SERVICE"))
                        .unwrap_or_else(|| "ookcite-mcp".into()),
                    value(lookup("OOKCITE_CREDENTIAL_ACCOUNT")).unwrap_or_else(|| "default".into()),
                )
            });
        let command_timeout = value(lookup("OOKCITE_API_KEY_TIMEOUT"))
            .and_then(|seconds| seconds.parse::<u64>().ok())
            .filter(|seconds| *seconds > 0)
            .map(Duration::from_secs)
            .unwrap_or_else(|| Duration::from_secs(10));
        Self {
            api_key,
            command,
            file,
            platform,
            command_timeout,
        }
    }
}

impl fmt::Debug for CredentialConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CredentialConfig")
            .field("api_key", &self.api_key.as_ref().map(|_| "[redacted]"))
            .field("command", &self.command.as_ref().map(|_| "[configured]"))
            .field("file", &self.file)
            .field("platform", &self.platform)
            .field("command_timeout", &self.command_timeout)
            .finish()
    }
}

pub async fn load_credential<B: KeyringBackend>(
    config: &CredentialConfig,
    backend: &B,
) -> anyhow::Result<Option<SecretString>> {
    load_credential_with_command_loader(config, backend, |command, command_timeout| {
        let command = command.to_string();
        async move { load_command_credential(&command, command_timeout).await }
    })
    .await
}

#[doc(hidden)]
pub enum CommandCredential {
    Loaded(SecretString),
    TimedOut,
}

pub async fn load_credential_with_command_loader<B, L, Fut>(
    config: &CredentialConfig,
    backend: &B,
    mut command_loader: L,
) -> anyhow::Result<Option<SecretString>>
where
    B: KeyringBackend,
    L: FnMut(&str, Duration) -> Fut,
    Fut: Future<Output = anyhow::Result<CommandCredential>>,
{
    if let Some(value) = config
        .api_key
        .as_ref()
        .filter(|value| !value.expose_secret().trim().is_empty())
    {
        if is_unfilled(value.expose_secret()) {
            anyhow::bail!(
                "OOKCITE_API_KEY holds the text of the client configuration, not a key, because \
                 the variable it names is not set where the client runs. Set that variable, or \
                 remove OOKCITE_API_KEY from the configuration to use OokCite without a key"
            )
        }
        return Ok(Some(value.clone()));
    }
    if let Some(command) = config
        .command
        .as_deref()
        .filter(|value| present(Some(value)))
    {
        match command_loader(command, config.command_timeout).await? {
            CommandCredential::Loaded(credential) => return Ok(Some(credential)),
            // As for a command that fails: the file or the keyring can hold
            // the key of another account.
            CommandCredential::TimedOut => anyhow::bail!("credential command timed out"),
        }
    }
    if let Some(path) = config.file.as_ref() {
        let value = tokio::fs::read_to_string(path)
            .await
            .map_err(|_| anyhow::anyhow!("credential file could not be read"))?;
        let value = value.trim();
        if value.is_empty() {
            anyhow::bail!("credential file is empty")
        }
        return Ok(Some(SecretString::new(value.into())));
    }
    if let Some((service, account)) = config.platform.as_ref() {
        if let Some(secret) = backend.get_password(service, account)? {
            return Ok(Some(secret));
        }
    }
    Ok(None)
}

/// A client passes a reference such as `${OOKCITE_API_KEY}` on as it is when
/// the variable is not set.
fn is_unfilled(value: &str) -> bool {
    let value = value.trim();
    value.starts_with("${") && value.ends_with('}')
}

async fn load_command_credential(
    retrieval_command: &str,
    command_timeout: Duration,
) -> anyhow::Result<CommandCredential> {
    const REAP_GRACE: Duration = Duration::from_millis(200);
    #[cfg(windows)]
    let mut command = {
        // Windows behavior is unchanged.
        let mut command = tokio::process::Command::new("cmd");
        command.args(["/C", retrieval_command]);
        command
    };
    #[cfg(not(windows))]
    let mut command = {
        let mut command = tokio::process::Command::new("sh");
        command.args(["-c", retrieval_command]);
        // Run the retrieval shell in its own process group so timeout cleanup
        // can terminate the whole pipeline, not only the shell process itself.
        #[cfg(unix)]
        command.process_group(0);
        command
    };
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let child = command
        .spawn()
        .map_err(|_| anyhow::anyhow!("credential command could not be started"))?;
    #[cfg(unix)]
    let mut process_group = ChildProcessGroup::new(child.id());
    let output_future = child.wait_with_output();
    tokio::pin!(output_future);
    let output = match tokio::time::timeout(command_timeout, &mut output_future).await {
        Ok(output) => {
            #[cfg(unix)]
            process_group.disarm();
            output.map_err(|_| anyhow::anyhow!("credential command could not be started"))?
        }
        Err(_) => {
            #[cfg(unix)]
            process_group.kill_now();
            let _ = tokio::time::timeout(REAP_GRACE, &mut output_future).await;
            return Ok(CommandCredential::TimedOut);
        }
    };
    if !output.status.success() {
        anyhow::bail!("credential command failed")
    }
    let output = String::from_utf8(output.stdout)
        .map_err(|_| anyhow::anyhow!("credential command returned invalid text"))?;
    let value = output.lines().next().unwrap_or_default().trim();
    if value.is_empty() {
        anyhow::bail!("credential command returned no credential")
    }
    Ok(CommandCredential::Loaded(SecretString::new(value.into())))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CredentialSource {
    Environment,
    Command,
    File,
    Platform,
}

pub fn choose_source(
    api_key: Option<&str>,
    command: Option<&str>,
    file: Option<&str>,
    platform: bool,
) -> Option<CredentialSource> {
    if present(api_key) {
        Some(CredentialSource::Environment)
    } else if present(command) {
        Some(CredentialSource::Command)
    } else if present(file) {
        Some(CredentialSource::File)
    } else if platform {
        Some(CredentialSource::Platform)
    } else {
        None
    }
}

fn present(value: Option<&str>) -> bool {
    value.is_some_and(|value| !value.trim().is_empty())
}

#[cfg(unix)]
struct ChildProcessGroup {
    leader_pid: Option<rustix::process::Pid>,
}

#[cfg(unix)]
impl ChildProcessGroup {
    fn new(leader_pid: Option<u32>) -> Self {
        let leader_pid = leader_pid
            .and_then(|pid| i32::try_from(pid).ok())
            .and_then(rustix::process::Pid::from_raw);
        Self { leader_pid }
    }

    fn disarm(&mut self) {
        self.leader_pid = None;
    }

    fn kill_now(&mut self) {
        if let Some(leader_pid) = self.leader_pid.take() {
            let _ = rustix::process::kill_process_group(leader_pid, rustix::process::Signal::KILL);
        }
    }
}

#[cfg(unix)]
impl Drop for ChildProcessGroup {
    fn drop(&mut self) {
        self.kill_now();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    #[cfg(unix)]
    use std::path::Path;
    use std::sync::{Arc, Mutex};
    #[cfg(unix)]
    use std::time::Instant;

    #[derive(Default)]
    struct MemoryKeyring {
        values: Mutex<HashMap<(String, String), String>>,
    }

    impl KeyringBackend for MemoryKeyring {
        fn get_password(
            &self,
            service: &str,
            account: &str,
        ) -> anyhow::Result<Option<SecretString>> {
            Ok(self
                .values
                .lock()
                .unwrap()
                .get(&(service.to_string(), account.to_string()))
                .cloned()
                .map(SecretString::new))
        }

        fn set_password(
            &self,
            service: &str,
            account: &str,
            secret: &SecretString,
        ) -> anyhow::Result<()> {
            self.values.lock().unwrap().insert(
                (service.to_string(), account.to_string()),
                secret.expose_secret().to_string(),
            );
            Ok(())
        }

        fn delete_password(&self, service: &str, account: &str) -> anyhow::Result<()> {
            self.values
                .lock()
                .unwrap()
                .remove(&(service.to_string(), account.to_string()));
            Ok(())
        }
    }

    #[tokio::test]
    async fn command_timeout_without_fallback_returns_timeout_error() {
        let backend = MemoryKeyring::default();
        let observed_timeout = Arc::new(Mutex::new(None));
        let timeout_recorder = Arc::clone(&observed_timeout);
        let timeout = Duration::from_secs(1);
        let config = CredentialConfig {
            api_key: None,
            command: Some("ignored".into()),
            file: None,
            platform: None,
            command_timeout: timeout,
        };
        let error = load_credential_with_command_loader(&config, &backend, move |_, received| {
            let timeout_recorder = Arc::clone(&timeout_recorder);
            async move {
                *timeout_recorder.lock().unwrap() = Some(received);
                Ok(CommandCredential::TimedOut)
            }
        })
        .await
        .unwrap_err();
        assert_eq!(*observed_timeout.lock().unwrap(), Some(timeout));
        assert_eq!(error.to_string(), "credential command timed out");
    }

    #[tokio::test]
    async fn command_timeout_fails_closed_before_file_or_keyring() {
        let backend = MemoryKeyring::default();
        backend
            .set_password("svc", "acct", &SecretString::new("platform-secret".into()))
            .unwrap();
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("credential");
        std::fs::write(&file, "file-secret\n").unwrap();
        let config = CredentialConfig {
            api_key: None,
            command: Some("never-completes".into()),
            file: Some(file),
            platform: Some(("svc".into(), "acct".into())),
            command_timeout: Duration::from_secs(1),
        };
        let error = load_credential_with_command_loader(&config, &backend, |_, _| async {
            Ok(CommandCredential::TimedOut)
        })
        .await
        .unwrap_err()
        .to_string();
        assert_eq!(error, "credential command timed out");
        assert!(!error.contains("file-secret"));
        assert!(!error.contains("platform-secret"));

        // A file that cannot be read must not replace the timeout either.
        let unreadable = CredentialConfig {
            file: Some(directory.path().to_path_buf()),
            ..config
        };
        let error = load_credential_with_command_loader(&unreadable, &backend, |_, _| async {
            Ok(CommandCredential::TimedOut)
        })
        .await
        .unwrap_err()
        .to_string();
        assert_eq!(error, "credential command timed out");
        assert!(!error.contains("could not be read"));
    }

    #[tokio::test]
    async fn command_timeout_with_empty_platform_still_reports_timeout() {
        let backend = MemoryKeyring::default();
        let config = CredentialConfig {
            api_key: None,
            command: Some("never-completes".into()),
            file: None,
            platform: Some(("ookcite-mcp".into(), "default".into())),
            command_timeout: Duration::from_secs(1),
        };
        let error = load_credential_with_command_loader(&config, &backend, |_, _| async {
            Ok(CommandCredential::TimedOut)
        })
        .await
        .unwrap_err();
        assert_eq!(error.to_string(), "credential command timed out");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn command_timeout_kills_pipeline_grandchildren() {
        let backend = MemoryKeyring::default();
        let directory = tempfile::tempdir().unwrap();
        let pid_file = directory.path().join("grandchild.pid");
        let fifo_path = directory.path().join("grandchild.wait");
        std::process::Command::new("mkfifo")
            .arg(&fifo_path)
            .status()
            .unwrap();
        let command = format!(
            "(sh -c 'printf %s \"$$\" > {}; exec cat < {}' | cat >/dev/null)",
            pid_file.display(),
            fifo_path.display()
        );
        let timeout = Duration::from_secs(3);
        let ready_timeout = Duration::from_secs(1);
        let config = CredentialConfig {
            api_key: None,
            command: Some(command),
            file: None,
            platform: None,
            command_timeout: timeout,
        };
        let load = tokio::spawn(async move { load_credential(&config, &backend).await });
        wait_for_path(&pid_file, ready_timeout).await;
        let error = tokio::time::timeout(timeout + Duration::from_secs(2), load)
            .await
            .expect("load_credential hung after timeout")
            .unwrap()
            .unwrap_err();
        assert_eq!(error.to_string(), "credential command timed out");

        let pid = std::fs::read_to_string(&pid_file)
            .unwrap()
            .trim()
            .parse::<i32>()
            .unwrap();
        let exited = wait_for_process_exit(pid, Duration::from_secs(5)).await;
        assert!(exited, "grandchild {pid} stayed alive after timeout");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn command_timeout_is_not_delayed_by_escaped_descendant() {
        let backend = MemoryKeyring::default();
        let timeout = Duration::from_secs(1);
        let grace = Duration::from_millis(400);
        let command = "setsid sleep 4 & sleep 60";
        let config = CredentialConfig {
            api_key: None,
            command: Some(command.into()),
            file: None,
            platform: None,
            command_timeout: timeout,
        };
        let started = Instant::now();
        let error = tokio::time::timeout(
            timeout + Duration::from_secs(6),
            load_credential(&config, &backend),
        )
        .await
        .expect("load_credential hung unexpectedly")
        .unwrap_err();
        let elapsed = started.elapsed();
        assert_eq!(error.to_string(), "credential command timed out");
        assert!(
            elapsed <= timeout + grace,
            "timeout error took {:?}, expected at most {:?}",
            elapsed,
            timeout + grace
        );
    }

    #[cfg(unix)]
    async fn wait_for_path(path: &Path, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if path.exists() {
                return;
            }
            tokio::task::yield_now().await;
        }
        panic!(
            "path {} was never created before {:?}",
            path.display(),
            timeout
        );
    }

    #[cfg(unix)]
    async fn wait_for_process_exit(pid: i32, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if !process_is_running(pid) {
                return true;
            }
            tokio::task::yield_now().await;
        }
        !process_is_running(pid)
    }

    #[cfg(unix)]
    fn process_is_running(pid: i32) -> bool {
        let Some(pid) = rustix::process::Pid::from_raw(pid) else {
            return false;
        };
        match rustix::process::test_kill_process(pid) {
            Ok(()) => true,
            Err(rustix::io::Errno::SRCH) => false,
            Err(rustix::io::Errno::PERM) => true,
            Err(_) => true,
        }
    }
}
