use ookcite_mcp::connect::{
    dashboard_base, finalize_installation, generate_pkce, open_browser_or_device,
    poll_device_until_authorized, random_journey_id, random_token, ConnectMode, DashboardClient,
    LoopbackListener, StartBrowserRequest, StartDeviceRequest, SystemBrowser, DASHBOARD_API,
};
use ookcite_mcp::credentials::{
    CredentialReference, CredentialSink, PlatformCredentialSink, ProtectedFileSink,
    StoreCommandSink, SystemKeyring,
};
use ookcite_mcp::endpoints;

use crate::constants::{api_base_url, ANON_DAILY_LOOKUPS, API, VERSION};

fn setup_banner() -> String {
    format!("OokCite MCP v{VERSION} -- Setup\n")
}

#[derive(serde::Deserialize)]
struct MeResponse {
    authenticated: bool,
    #[serde(default)]
    username: Option<String>,
    plan: String,
    lookups_remaining: u64,
    lookups_limit: u64,
}

/// The servers this setup asks. The client has to ask the same ones later.
struct Servers {
    api: String,
    dashboard: String,
}

impl Servers {
    fn configured() -> anyhow::Result<Self> {
        let dashboard = std::env::var("OOKCITE_DASHBOARD_API").ok();
        Ok(Self {
            api: api_base_url(),
            dashboard: dashboard_base(dashboard.as_deref()).map_err(anyhow::Error::msg)?,
        })
    }

    /// Client settings for servers other than the public ones. A client
    /// without them sends a key that was checked here to the public service.
    fn client_env(&self) -> Vec<(String, String)> {
        [
            ("OOKCITE_API", &self.api, API),
            ("OOKCITE_DASHBOARD_API", &self.dashboard, DASHBOARD_API),
        ]
        .into_iter()
        .filter(|(_, address, public)| address.as_str() != *public)
        .map(|(name, address, _)| (name.to_string(), address.clone()))
        .collect()
    }
}

mod launcher;
use launcher::{find_binary, npx};

/// Wall-clock limit for one `npx add-mcp` invocation before it is killed.
const ADD_MCP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// What the server says about a key.
enum KeyCheck {
    Accepted(MeResponse),
    Refused,
    /// The server gave no verdict, for this reason.
    Unchecked(String),
}

async fn validate_key(api_base: &str, api_key: &str) -> KeyCheck {
    // The program would not start with a key that no header can carry.
    let Some(api_key) = crate::inbound_auth::sanitize_api_key(api_key) else {
        return KeyCheck::Refused;
    };
    let answer = async {
        crate::constants::build_api_client(5, reqwest::header::HeaderMap::new())?
            .get(endpoints::ME.url(api_base, &[]))
            .header("origin", "https://ookcite.turtletech.us")
            .bearer_auth(api_key)
            .send()
            .await
    };
    let response = match answer.await {
        Ok(response) => response,
        Err(error) => return KeyCheck::Unchecked(crate::policy::scrub_error(&error)),
    };
    let status = response.status();
    if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
        return KeyCheck::Refused;
    }
    if !status.is_success() {
        return KeyCheck::Unchecked(status.to_string());
    }
    match crate::cli::read_capped_json::<MeResponse>(response, crate::cli::ME_BODY_LIMIT).await {
        Ok(me) if me.authenticated => KeyCheck::Accepted(me),
        Ok(_) => KeyCheck::Refused,
        Err(error) => KeyCheck::Unchecked(error),
    }
}

/// The client settings: the key, when there is one, and the servers it is for.
fn client_env(api_key: Option<&str>, own_servers: &[(String, String)]) -> Vec<(String, String)> {
    api_key
        .map(|key| ("OOKCITE_API_KEY".to_string(), key.to_string()))
        .into_iter()
        .chain(own_servers.iter().cloned())
        .collect()
}

/// The configuration entry for a client that add-mcp does not reach.
fn manual_entry(environment: &[(String, String)]) -> String {
    let settings = environment
        .iter()
        .map(|(name, value)| {
            let value = serde_json::Value::from(value.as_str());
            format!("        \"{name}\": {value}")
        })
        .collect::<Vec<_>>()
        .join(",\n");
    format!(
        r#"{{
  "mcpServers": {{
    "ookcite": {{
      "command": "npx",
      "args": ["-y", "@turtletech/ookcite-mcp"],
      "env": {{
{settings}
      }}
    }}
  }}
}}"#
    )
}

/// Print a portable configuration snippet when automatic setup is unavailable.
fn print_manual_config(key_placeholder: Option<&str>) {
    let own_servers = Servers::configured()
        .map(|servers| servers.client_env())
        .unwrap_or_default();
    let environment = client_env(key_placeholder, &own_servers);

    println!("\n--- Manual MCP configuration ---");
    println!("  Locate the MCP configuration in your client's documentation.");
    println!("  Merge this entry under mcpServers:");
    for line in manual_entry(&environment).lines() {
        println!("  {line}");
    }

    println!("\nEnv knobs (all clients):");
    println!("  OOKCITE_API_KEY          optional; collections + higher rate limits");
    println!(
        "  OOKCITE_API              optional; override API base (default ookcite-api.turtletech.us)"
    );
    println!("  OOKCITE_PROVIDERS=off    skip Crossref, DataCite, Zenodo, and doi.org");
    println!("  OOKCITE_CROSSREF_API     Crossref base (default https://api.crossref.org)");
    println!("  OOKCITE_DATACITE_API     DataCite base (default https://api.datacite.org)");
    println!("  OOKCITE_ZENODO_API       Zenodo base (default https://zenodo.org/api)");
    println!("  OOKCITE_DOI_API          DOI handle base (default https://doi.org/api)");
    println!(
        "  OOKCITE_STARTUP_PROBES=1 optional; extra auth/update checks on stderr at MCP launch"
    );
    println!("  OOKCITE_MCP_READ_ONLY=1  hard-disable collection mutations (review automation)");
    println!("  OOKCITE_MCP_ALLOW_MUTATE=0 deny mutations; omit or =1 to allow (default allow)");
    println!("  OOKCITE_RIDLEY_MODE      local (default) or metadata-only remote");
    println!("  OOKCITE_RIDLEY_REPLICA   local ridley-core replica path");
    println!("  OOKCITE_RIDLEY_TT        tt executable path (default: tt on PATH)");
    println!("  ookcite-mcp doctor       CLI readiness report (policy + API health + /me)");
}

async fn run_status_with_timeout(
    cmd: &mut tokio::process::Command,
    timeout: std::time::Duration,
) -> Result<bool, String> {
    cmd.stdin(std::process::Stdio::null()).kill_on_drop(true);
    match tokio::time::timeout(timeout, cmd.status()).await {
        Ok(Ok(status)) => Ok(status.success()),
        Ok(Err(e)) => Err(e.to_string()),
        Err(_) => {
            if timeout.subsec_nanos() == 0 {
                Err(format!("timed out after {}s", timeout.as_secs()))
            } else {
                Err(format!("timed out after {:.3}s", timeout.as_secs_f64()))
            }
        }
    }
}

/// Arguments for `npx` that install the OokCite MCP server in detected clients.
fn add_mcp_arguments(target: &str, environment: Vec<(String, String)>) -> Vec<String> {
    let mut arguments =
        Vec::from(["-y", "add-mcp", target, "--name", "ookcite", "-y", "--all"].map(String::from));
    for (name, value) in environment {
        arguments.push("--env".into());
        arguments.push(format!("{name}={value}"));
    }
    arguments
}

/// Run `npx add-mcp` to install the OokCite MCP server in detected clients.
async fn run_add_mcp(api_key: Option<&str>, own_servers: &[(String, String)]) -> bool {
    // Determine the command target: full binary path if installed, else npx package.
    let target = if let Some(bin_path) = find_binary() {
        bin_path
    } else {
        "npx -y @turtletech/ookcite-mcp".to_string()
    };

    let mut cmd = match npx() {
        Ok(cmd) => tokio::process::Command::from(cmd),
        Err(error) => {
            eprintln!("Failed to locate npx: {error}");
            return false;
        }
    };
    cmd.args(add_mcp_arguments(&target, client_env(api_key, own_servers)));

    println!("Running: npx add-mcp {} --name ookcite --all", target);
    for (name, value) in own_servers {
        println!("  with {name}={value}");
    }
    match run_status_with_timeout(&mut cmd, ADD_MCP_TIMEOUT).await {
        Ok(success) => success,
        Err(e) => {
            eprintln!("Failed to run add-mcp: {e}");
            false
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum CredentialDestination {
    Platform,
    Command { store: String, retrieve: String },
    File(std::path::PathBuf),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ConnectOptions {
    measure_activation: bool,
    destination: CredentialDestination,
    device_only: bool,
    replace_credential: bool,
    replace_config: bool,
}

/// The argument after `name`. An empty one is as good as none.
fn flag_value(args: &[String], name: &str) -> anyhow::Result<Option<String>> {
    let Some(position) = args.iter().position(|argument| argument == name) else {
        return Ok(None);
    };
    let value = args
        .get(position + 1)
        .filter(|value| !value.trim().is_empty() && !value.starts_with("--"))
        .ok_or_else(|| anyhow::anyhow!("{name} requires a value"))?;
    Ok(Some(value.clone()))
}

/// The key to configure. `--key` wins over `OOKCITE_API_KEY`, and a blank
/// variable counts as unset.
fn requested_key(args: &[String]) -> anyhow::Result<Option<String>> {
    let key = flag_value(args, "--key")?.or_else(|| std::env::var("OOKCITE_API_KEY").ok());
    Ok(key
        .map(|key| key.trim().to_string())
        .filter(|key| !key.is_empty()))
}

fn parse_connect_options(args: &[String]) -> anyhow::Result<Option<ConnectOptions>> {
    if !args.iter().any(|argument| argument == "--connect") {
        if args.iter().any(|arg| arg == "--measure-activation") {
            anyhow::bail!("--measure-activation requires --connect")
        }
        return Ok(None);
    }
    if args.iter().any(|argument| argument == "--key") {
        anyhow::bail!("--connect and --key cannot be used together")
    }
    let store = flag_value(args, "--store-command")?;
    let retrieve = flag_value(args, "--retrieve-command")?;
    let file = flag_value(args, "--credential-file")?;
    let destination = match (store, retrieve, file) {
        (None, None, None) => CredentialDestination::Platform,
        (Some(store), Some(retrieve), None) => CredentialDestination::Command { store, retrieve },
        (None, None, Some(path)) => CredentialDestination::File(path.into()),
        (Some(_), None, None) | (None, Some(_), None) => {
            anyhow::bail!("--store-command and --retrieve-command must be used together")
        }
        _ => anyhow::bail!("select only one credential destination"),
    };
    Ok(Some(ConnectOptions {
        measure_activation: args.iter().any(|arg| arg == "--measure-activation"),
        destination,
        device_only: args.iter().any(|argument| argument == "--device"),
        replace_credential: args
            .iter()
            .any(|argument| argument == "--replace-credential"),
        replace_config: args.iter().any(|argument| argument == "--replace-config"),
    }))
}

fn connected_add_mcp_arguments(
    target: &str,
    reference: &CredentialReference,
    journey_id: &str,
    own_servers: &[(String, String)],
) -> Vec<String> {
    let mut environment = ookcite_mcp::connect::connection_config_env(reference, journey_id);
    environment.extend_from_slice(own_servers);
    add_mcp_arguments(target, environment)
}

fn listing_contains_ookcite(listing: &str) -> bool {
    listing.split_whitespace().any(|word| {
        word.trim_matches(|character: char| !character.is_ascii_alphanumeric() && character != '-')
            .eq_ignore_ascii_case("ookcite")
    })
}

async fn existing_ookcite_configuration() -> anyhow::Result<bool> {
    let mut command = tokio::process::Command::from(npx()?);
    command
        .args(["-y", "add-mcp", "list"])
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    match tokio::time::timeout(ADD_MCP_TIMEOUT, command.output()).await {
        Ok(Ok(output)) if output.status.success() => Ok(listing_contains_ookcite(
            &String::from_utf8_lossy(&output.stdout),
        )),
        _ => anyhow::bail!("could not inspect existing MCP configuration"),
    }
}

fn installation_target(mut target: String, measure_activation: bool) -> String {
    if measure_activation {
        target.push_str(" --measure-activation");
    }
    target
}

fn run_connected_add_mcp(
    reference: &CredentialReference,
    journey_id: &str,
    own_servers: &[(String, String)],
    measure_activation: bool,
) -> anyhow::Result<()> {
    let target = find_binary().unwrap_or_else(|| "npx -y @turtletech/ookcite-mcp".into());
    let target = installation_target(target, measure_activation);
    let arguments = connected_add_mcp_arguments(&target, reference, journey_id, own_servers);
    let status = npx()?
        .args(arguments)
        .stdin(std::process::Stdio::null())
        .status()
        .map_err(|_| anyhow::anyhow!("add-mcp could not be started"))?;
    if !status.success() {
        anyhow::bail!("add-mcp failed")
    }
    Ok(())
}

async fn exchange_connected_credential(
    dashboard: &DashboardClient,
    device_only: bool,
) -> anyhow::Result<(ookcite_mcp::connect::ExchangeResult, String)> {
    let pkce = generate_pkce();
    let state = random_token();
    let journey_id = random_journey_id();

    let authorization_code = if device_only {
        let started = dashboard
            .start_device(StartDeviceRequest {
                journey_id: &journey_id,
                code_challenge: &pkce.challenge,
                code_challenge_method: "S256",
                state: &state,
            })
            .await?;
        println!("Open: {}", started.verification_uri);
        println!("Enter code: {}", started.user_code);
        poll_device_until_authorized(dashboard, &started, &state).await?
    } else {
        let listener = LoopbackListener::bind(0).await?;
        let callback_port = listener.local_addr()?.port();
        let started = dashboard
            .start_browser(StartBrowserRequest {
                journey_id: &journey_id,
                code_challenge: &pkce.challenge,
                code_challenge_method: "S256",
                state: &state,
                callback_port,
            })
            .await?;
        match open_browser_or_device(&SystemBrowser, &started.authorization_url) {
            ConnectMode::Browser => {
                println!("Complete the OokCite connection in your browser.");
                match listener
                    .wait_for_callback(&state, std::time::Duration::from_secs(started.expires_in))
                    .await
                {
                    Ok(code) => code,
                    Err(error) => {
                        let _ = dashboard.cancel(&started.authorization_id, &state).await;
                        return Err(error.into());
                    }
                }
            }
            ConnectMode::Device => {
                let _ = dashboard.cancel(&started.authorization_id, &state).await;
                let device = dashboard
                    .start_device(StartDeviceRequest {
                        journey_id: &journey_id,
                        code_challenge: &pkce.challenge,
                        code_challenge_method: "S256",
                        state: &state,
                    })
                    .await?;
                println!("Open: {}", device.verification_uri);
                println!("Enter code: {}", device.user_code);
                poll_device_until_authorized(dashboard, &device, &state).await?
            }
        }
    };
    let exchange = dashboard
        .exchange(&authorization_code, &pkce.verifier, &state)
        .await?;
    Ok((exchange, journey_id))
}

#[cfg(windows)]
fn store_command(command: String) -> Vec<String> {
    vec!["cmd".into(), "/C".into(), command]
}

#[cfg(not(windows))]
fn store_command(command: String) -> Vec<String> {
    vec!["sh".into(), "-c".into(), command]
}

async fn install_connected_with_sink<S: CredentialSink + ?Sized>(
    dashboard: &DashboardClient,
    exchange: &ookcite_mcp::connect::ExchangeResult,
    journey_id: &str,
    servers: &Servers,
    measure_activation: bool,
    sink: &S,
) -> anyhow::Result<CredentialReference> {
    finalize_installation(dashboard, &servers.api, exchange, sink, |reference| {
        run_connected_add_mcp(
            reference,
            journey_id,
            &servers.client_env(),
            measure_activation,
        )
    })
    .await
}

fn resolve_destination(options: &mut ConnectOptions) -> anyhow::Result<()> {
    if let CredentialDestination::File(path) = &mut options.destination {
        // The client starts in its own working directory. The file does not
        // have to exist when the user selects it.
        let absolute = std::path::absolute(&*path)?;
        if absolute.to_str().is_none() {
            anyhow::bail!("the credential file path must be valid UTF-8")
        }
        *path = absolute;
    }
    Ok(())
}

async fn run_connect(mut options: ConnectOptions) -> anyhow::Result<()> {
    resolve_destination(&mut options)?;
    let servers = Servers::configured()?;
    if options.measure_activation && (servers.api != API || servers.dashboard != DASHBOARD_API) {
        anyhow::bail!(
            "Optional usage measurement requires the hosted account and citation services"
        )
    }
    // Before the sign-in, which creates a key.
    if !options.replace_config && existing_ookcite_configuration().await? {
        anyhow::bail!("OokCite is already configured; use --replace-config to replace it")
    }
    for (name, value) in servers.client_env() {
        println!("Using {name}={value}");
    }
    let dashboard = DashboardClient::new(servers.dashboard.clone());
    let (exchange, journey_id) =
        exchange_connected_credential(&dashboard, options.device_only).await?;

    let reference = match &options.destination {
        CredentialDestination::Platform => {
            let backend = SystemKeyring;
            let sink = PlatformCredentialSink::new(&backend, "ookcite-mcp", "default")
                .allow_replace(options.replace_credential);
            install_connected_with_sink(
                &dashboard,
                &exchange,
                &journey_id,
                &servers,
                options.measure_activation,
                &sink,
            )
            .await?
        }
        CredentialDestination::Command { store, retrieve } => {
            let sink = StoreCommandSink {
                command: store_command(store.clone()),
                retrieve_command: retrieve.clone(),
            };
            install_connected_with_sink(
                &dashboard,
                &exchange,
                &journey_id,
                &servers,
                options.measure_activation,
                &sink,
            )
            .await?
        }
        CredentialDestination::File(path) => {
            let sink = ProtectedFileSink::new(path);
            install_connected_with_sink(
                &dashboard,
                &exchange,
                &journey_id,
                &servers,
                options.measure_activation,
                &sink,
            )
            .await?
        }
    };
    println!(
        "OokCite connected with a {:?} credential reference.",
        reference
    );
    println!("Restart MCP clients or reload their MCP servers to activate OokCite.");
    Ok(())
}

fn requests_help(args: &[String]) -> bool {
    args.iter()
        .any(|argument| argument == "--help" || argument == "-h")
}

fn setup_usage() -> String {
    "\
Usage: ookcite-mcp setup [options]

  --key KEY                 Configure detected clients with this API key
  --connect                 Sign in and store a credential reference
  --measure-activation      Share signed-in lookup milestones for this installation (off by default)
  --device                  Use a device code instead of a browser callback
  --store-command CMD       Save the credential with this command
  --retrieve-command CMD    Read the credential with this command
  --credential-file PATH    Save the credential in this file
  --replace-credential      Replace a credential that is already stored
  --replace-config          Replace an OokCite client entry that already exists
  -h, --help                Show this help and exit
"
    .to_string()
}

pub async fn run(args: &[String]) -> bool {
    // Help has to win before key checks and add-mcp. Those write client
    // configuration, and a request for usage is not a request to do that.
    if requests_help(args) {
        println!("{}", setup_usage());
        return true;
    }
    println!("{}", setup_banner());

    match parse_connect_options(args) {
        Ok(Some(options)) => {
            if let Err(error) = run_connect(options).await {
                eprintln!("OokCite connection failed: {error}");
                return false;
            }
            return true;
        }
        Ok(None) => {}
        Err(error) => {
            eprintln!("OokCite setup options are invalid: {error}");
            return false;
        }
    }

    let requested = Servers::configured().and_then(|servers| Ok((servers, requested_key(args)?)));
    let (servers, mut api_key) = match requested {
        Ok(requested) => requested,
        Err(error) => {
            eprintln!("OokCite setup options are invalid: {error}");
            return false;
        }
    };

    let mut refused = false;
    if let Some(ref key) = api_key {
        print!("Validating API key... ");
        let check = validate_key(&servers.api, key).await;
        match check {
            KeyCheck::Accepted(me) => {
                println!("OK");
                println!("  Account: {}", me.username.as_deref().unwrap_or("unknown"));
                println!("  Plan: {}", me.plan);
                if crate::constants::is_unlimited_limit(me.lookups_limit) {
                    println!("  Lookups: unlimited\n");
                } else {
                    println!(
                        "  Lookups: {}/{} remaining today\n",
                        me.lookups_remaining, me.lookups_limit
                    );
                }
            }
            KeyCheck::Unchecked(reason) => {
                println!("NOT CHECKED");
                println!(
                    "  No answer about the key from {}: {reason}",
                    crate::policy::redact_url(&servers.api)
                );
                println!("  The key is written as it is.\n");
            }
            KeyCheck::Refused => {
                refused = true;
                println!("FAILED");
                // The entry a client has may hold a key that works.
                let kept = match existing_ookcite_configuration().await {
                    Ok(false) => None,
                    Ok(true) => Some("your clients keep the OokCite entry they have".to_string()),
                    Err(error) => Some(error.to_string()),
                };
                if let Some(reason) = kept {
                    println!("  Key not recognized. Nothing was written: {reason}.");
                    return false;
                }
                println!("  Key not recognized. Continuing with keyless config.\n");
                api_key = None;
            }
        }
    } else {
        println!("No API key provided (anonymous mode: {ANON_DAILY_LOOKUPS} lookups/day).");
        println!(
            "  Get a key at https://my.turtletech.us/signup?service=ookcite&source=ookcite_mcp"
        );
        println!("  Then re-run: ookcite-mcp setup --key YOUR_KEY\n");
    }

    // Use add-mcp to configure all detected clients.
    let own_servers = servers.client_env();
    let installed = run_add_mcp(api_key.as_deref(), &own_servers).await;
    if installed {
        println!("\nSetup complete for clients detected by add-mcp.");
    } else {
        println!("\nadd-mcp failed. You can configure manually:");
        let target = find_binary().unwrap_or_else(|| "npx -y @turtletech/ookcite-mcp".into());
        let settings = own_servers
            .iter()
            .map(|(name, value)| format!(" --env {name}={value}"))
            .collect::<String>();
        println!("  npx add-mcp {target} --name ookcite{settings}");
    }

    print_manual_config(Some("your_key_here"));

    if api_key.is_none() {
        println!("\nTo add an API key later, re-run:");
        println!("  ookcite-mcp setup --key YOUR_KEY");
    }
    if installed {
        println!("\nRestart your MCP clients (or reload MCP servers) to activate OokCite.");
    }
    installed && !refused
}

#[cfg(test)]
mod tests {
    use super::*;
    use ookcite_mcp::credentials::CredentialReference;
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn the_setup_check_asks_the_configured_api() {
        let api = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/me"))
            .and(header("authorization", "Bearer ookc_test"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "authenticated": true,
                "username": "ada",
                "plan": "academic",
                "lookups_remaining": 12,
                "lookups_limit": 20_000
            })))
            .expect(1)
            .mount(&api)
            .await;
        let KeyCheck::Accepted(me) = validate_key(&api.uri(), "ookc_test").await else {
            panic!("the key was not accepted");
        };
        assert_eq!(me.username.as_deref(), Some("ada"));
    }

    #[tokio::test]
    async fn only_an_answer_about_the_key_is_a_verdict() {
        for (status, body, refused) in [
            (
                200,
                r#"{"authenticated":false,"plan":"Free","lookups_remaining":20,"lookups_limit":20}"#,
                true,
            ),
            (401, r#"{"error":"unknown key"}"#, true),
            (403, "", true),
            (200, "<html>sign in to the network</html>", false),
            (404, "", false),
            (429, "", false),
            (503, "", false),
        ] {
            let api = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/api/v1/me"))
                .respond_with(ResponseTemplate::new(status).set_body_string(body))
                .mount(&api)
                .await;
            let check = validate_key(&api.uri(), "ookc_test").await;
            assert_eq!(
                matches!(check, KeyCheck::Refused),
                refused,
                "{status} {body}"
            );
            assert_eq!(
                matches!(check, KeyCheck::Unchecked(_)),
                !refused,
                "{status} {body}"
            );
        }
        let nobody = validate_key("http://127.0.0.1:9", "ookc_test").await;
        assert!(matches!(nobody, KeyCheck::Unchecked(_)));
        let unusable = validate_key("http://127.0.0.1:9", "ookc_two words").await;
        assert!(matches!(unusable, KeyCheck::Refused));
    }

    #[test]
    fn a_client_gets_the_addresses_that_are_not_the_public_ones() {
        let public = Servers {
            api: API.into(),
            dashboard: DASHBOARD_API.into(),
        };
        assert!(public.client_env().is_empty());

        let own = Servers {
            api: "https://cite.example.org".into(),
            dashboard: "http://127.0.0.1:9/api".into(),
        };
        let reference = CredentialReference::File {
            path: "/tmp/ookcite-key".into(),
        };
        let connected =
            connected_add_mcp_arguments("ookcite-mcp", &reference, "journey", &own.client_env());
        let with_key = add_mcp_arguments(
            "ookcite-mcp",
            client_env(Some("ookc_test"), &own.client_env()),
        );
        for arguments in [connected, with_key] {
            for setting in [
                "OOKCITE_API=https://cite.example.org",
                "OOKCITE_DASHBOARD_API=http://127.0.0.1:9/api",
            ] {
                let pair = ["--env".to_string(), setting.to_string()];
                assert!(arguments.windows(2).any(|w| w == pair), "{arguments:?}");
            }
        }
    }

    #[test]
    fn the_manual_entry_is_valid_json() {
        let own_servers = [(
            "OOKCITE_API".to_string(),
            "https://cite.example.org".to_string(),
        )];
        let entry = manual_entry(&client_env(Some(r#"a"b\c"#), &own_servers));
        let entry: serde_json::Value = serde_json::from_str(&entry).expect("JSON");
        let server = &entry["mcpServers"]["ookcite"];
        assert_eq!(server["command"], "npx");
        assert_eq!(server["env"]["OOKCITE_API_KEY"], r#"a"b\c"#);
        assert_eq!(server["env"]["OOKCITE_API"], "https://cite.example.org");
    }

    #[test]
    fn the_key_option_needs_a_value() {
        let arguments = |rest: &[&str]| {
            ["ookcite-mcp", "setup"]
                .iter()
                .chain(rest)
                .map(|argument| argument.to_string())
                .collect::<Vec<_>>()
        };
        let key = requested_key(&arguments(&["--key", " ookc_test "])).unwrap();
        assert_eq!(key.as_deref(), Some("ookc_test"));
        for missing in [&["--key"][..], &["--key", ""], &["--key", "--device"]] {
            let error = requested_key(&arguments(missing)).unwrap_err();
            assert_eq!(error.to_string(), "--key requires a value");
        }
    }

    #[tokio::test]
    async fn setup_help_returns_without_writing_client_config() {
        assert!(requests_help(&[
            "ookcite-mcp".into(),
            "setup".into(),
            "--help".into()
        ]));
        assert!(requests_help(&["-h".into()]));
        assert!(!requests_help(&[
            "ookcite-mcp".into(),
            "setup".into(),
            "--key".into(),
            "ookc_example".into()
        ]));
        assert!(!requests_help(&[
            "ookcite-mcp".into(),
            "setup".into(),
            "--connect".into()
        ]));
        let usage = setup_usage();
        assert!(usage.contains("--key"));
        assert!(usage.contains("--connect"));
        assert!(usage.contains("--help"));
        // `run` returns on this path before add-mcp and before any dashboard call.
        run(&["ookcite-mcp".into(), "setup".into(), "--help".into()]).await;
    }

    #[test]
    fn a_limit_above_u32_still_decodes() {
        let me: MeResponse = serde_json::from_value(serde_json::json!({
            "authenticated": true,
            "username": "op",
            "plan": "operator",
            "lookups_remaining": 5_000_000_000u64,
            "lookups_limit": 5_000_000_000u64
        }))
        .unwrap();
        assert!(me.authenticated);
        assert!(crate::constants::is_unlimited_limit(me.lookups_limit));
    }

    #[test]
    fn setup_banner_includes_current_version() {
        assert!(setup_banner().contains(VERSION));
        assert!(setup_banner().contains("OokCite MCP v"));
    }

    #[test]
    fn manual_config_documents_portable_setup() {
        let _ = print_manual_config as fn(Option<&str>);
        let src = include_str!("setup.rs");
        assert!(src.contains("Manual MCP configuration"));
        assert!(src.contains("mcpServers"));
        assert!(src.contains("@turtletech/ookcite-mcp"));
        assert!(src.contains("OOKCITE_STARTUP_PROBES"));
        assert!(src.contains("OOKCITE_PROVIDERS=off"));
        assert!(src.contains("OOKCITE_CROSSREF_API"));
        assert!(src.contains("OOKCITE_DATACITE_API"));
        assert!(src.contains("OOKCITE_ZENODO_API"));
        assert!(src.contains("OOKCITE_DOI_API"));
    }

    #[test]
    fn connect_options_default_to_platform_storage_and_support_explicit_sinks() {
        let defaults =
            parse_connect_options(&["ookcite-mcp".into(), "setup".into(), "--connect".into()])
                .unwrap()
                .unwrap();
        assert_eq!(defaults.destination, CredentialDestination::Platform);
        assert!(!defaults.device_only);
        assert!(!defaults.replace_credential);

        let helper = parse_connect_options(&[
            "ookcite-mcp".into(),
            "setup".into(),
            "--connect".into(),
            "--store-command".into(),
            "credential-cli store ookcite".into(),
            "--retrieve-command".into(),
            "credential-cli read ookcite".into(),
            "--device".into(),
        ])
        .unwrap()
        .unwrap();
        assert_eq!(
            helper.destination,
            CredentialDestination::Command {
                store: "credential-cli store ookcite".into(),
                retrieve: "credential-cli read ookcite".into(),
            }
        );
        assert!(helper.device_only);

        let file = parse_connect_options(&[
            "ookcite-mcp".into(),
            "setup".into(),
            "--connect".into(),
            "--credential-file".into(),
            "/tmp/ookcite-key".into(),
        ])
        .unwrap()
        .unwrap();
        assert_eq!(
            file.destination,
            CredentialDestination::File("/tmp/ookcite-key".into())
        );
    }

    #[test]
    fn a_client_keeps_the_credential_path_outside_the_setup_directory() {
        let mut options = parse_connect_options(&[
            "ookcite-mcp".into(),
            "setup".into(),
            "--connect".into(),
            "--credential-file".into(),
            "local keys/ookcite".into(),
        ])
        .unwrap()
        .unwrap();
        resolve_destination(&mut options).unwrap();
        let CredentialDestination::File(path) = options.destination else {
            panic!("unexpected credential destination");
        };
        assert!(path.is_absolute());
        assert_eq!(
            path,
            std::env::current_dir()
                .unwrap()
                .join("local keys")
                .join("ookcite")
        );
        let configured = connected_add_mcp_arguments(
            "ookcite-mcp",
            &CredentialReference::File { path: path.clone() },
            "",
            &[],
        );
        assert!(configured.contains(&format!("OOKCITE_API_KEY_FILE={}", path.display())));
    }

    #[test]
    fn connect_options_reject_ambiguous_or_incomplete_storage_flags() {
        let both = vec![
            "ookcite-mcp".into(),
            "setup".into(),
            "--connect".into(),
            "--credential-file".into(),
            "/tmp/key".into(),
            "--store-command".into(),
            "store".into(),
            "--retrieve-command".into(),
            "read".into(),
        ];
        assert!(parse_connect_options(&both).is_err());
        let missing_retrieval = vec![
            "ookcite-mcp".into(),
            "setup".into(),
            "--connect".into(),
            "--store-command".into(),
            "store".into(),
        ];
        assert!(parse_connect_options(&missing_retrieval).is_err());
    }

    #[test]
    fn connected_setup_requires_an_explicit_measurement_choice() {
        let mut args = vec!["ookcite-mcp".into(), "setup".into(), "--connect".into()];
        let flag = "--measure-activation";
        let off = parse_connect_options(&args).unwrap().unwrap();
        assert!(!off.measure_activation);
        args.push(flag.into());
        let on = parse_connect_options(&args).unwrap().unwrap();
        assert!(on.measure_activation);
        let target = "ookcite-mcp";
        assert_eq!(
            installation_target(target.into(), off.measure_activation),
            target
        );
        assert_eq!(
            installation_target(target.into(), on.measure_activation),
            format!("{target} {flag}")
        );
        assert!(parse_connect_options(&["setup".into(), flag.into()]).is_err());
        assert!(parse_connect_options(&[
            "setup".into(),
            "--connect".into(),
            "--credential-file".into(),
            flag.into()
        ])
        .is_err());
    }

    #[test]
    fn connected_add_mcp_arguments_contain_references_and_journey_but_no_key() {
        let journey = "018f47e2-19c3-7b8a-8f62-62fe39151ec4";
        for reference in [
            CredentialReference::Platform {
                service: "ookcite-mcp".into(),
                account: "default".into(),
            },
            CredentialReference::Command {
                retrieve_command: "credential-cli read ookcite".into(),
            },
            CredentialReference::File {
                path: "/tmp/ookcite-key".into(),
            },
        ] {
            let arguments = connected_add_mcp_arguments("ookcite-mcp", &reference, journey, &[]);
            let rendered = format!("{arguments:?}");
            assert!(rendered.contains("OOKCITE_JOURNEY_ID"));
            assert!(rendered.contains(journey));
            assert!(!rendered.contains("ookc_example-secret-value"));
            assert!(!arguments.iter().any(|argument| argument == "--key"));
        }
    }

    #[test]
    fn automatic_configuration_refuses_an_existing_named_server() {
        assert!(listing_contains_ookcite(
            "Editor\n  ookcite  stdio  npx -y @turtletech/ookcite-mcp\n"
        ));
        assert!(listing_contains_ookcite("ookcite: configured\n"));
        assert!(!listing_contains_ookcite("context7\nother-citation-tool\n"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn run_status_with_timeout_kills_slow_command() {
        let mut cmd = tokio::process::Command::new("/bin/sh");
        cmd.args(["-c", "exec sleep 5"]);
        let started = std::time::Instant::now();
        let err = run_status_with_timeout(&mut cmd, std::time::Duration::from_millis(100))
            .await
            .expect_err("slow command must time out");
        assert!(
            started.elapsed() < std::time::Duration::from_secs(2),
            "slow command was not killed promptly: {:?}",
            started.elapsed()
        );
        assert!(err.contains("timed out after 0.100s"), "{err}");
    }
}
