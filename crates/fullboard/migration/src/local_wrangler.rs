use std::{
    collections::BTreeMap,
    env,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    net::{Ipv4Addr, TcpListener},
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

use serde::Serialize;
use serde_json::Value;

use crate::Result;

/// The Wrangler release the Worker pins in `package.json` and every local
/// harness runs against.
pub const WRANGLER_VERSION: &str = "4.166.0";
pub const DEFAULT_DATABASE: &str = "fullboard-platform-local";
pub const DEFAULT_HEALTH_PATH: &str = "/v1/health";
pub const DEFAULT_STARTUP_TIMEOUT: Duration = Duration::from_secs(90);
pub const DEFAULT_TEARDOWN_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_LOG_TAIL: usize = 40;

pub struct LocalWrangler {
    binary: PathBuf,
    config: PathBuf,
    state: PathBuf,
    database: String,
    work: Option<PathBuf>,
}

impl LocalWrangler {
    pub fn new(binary: &str, config: &str, state: &str) -> Result<Self> {
        fs::create_dir_all(state)?;
        Ok(Self {
            binary: fs::canonicalize(binary)?,
            config: fs::canonicalize(config)?,
            state: fs::canonicalize(state)?,
            database: DEFAULT_DATABASE.to_owned(),
            work: None,
        })
    }

    pub fn with_database(mut self, database: &str) -> Self {
        self.database = database.to_owned();
        self
    }

    pub fn with_workdir(mut self, work: &Path) -> Result<Self> {
        self.work = Some(fs::canonicalize(work)?);
        Ok(self)
    }

    pub fn database(&self) -> &str {
        &self.database
    }

    /// Build a Wrangler invocation with the shared `--config --local
    /// --persist-to` tail. Callers append command-specific flags.
    pub fn command(&self, operation: &[&str]) -> Command {
        let mut command = Command::new(&self.binary);
        command.args(operation).arg("--config").arg(&self.config).arg("--local").arg("--persist-to").arg(&self.state);
        if let Some(work) = &self.work {
            command.current_dir(work);
        }
        command
    }

    pub fn output(&self, operation: &[&str]) -> Result<Output> {
        Ok(self.command(operation).output()?)
    }

    pub fn run(&self, operation: &[&str]) -> Result<()> {
        let status = self.command(operation).status()?;
        if !status.success() {
            return Err(format!("local Wrangler command failed with {status}").into());
        }
        Ok(())
    }
}

pub fn utf8_path(path: &Path) -> Result<&str> {
    path.to_str().ok_or_else(|| "Wrangler requires a UTF-8 file path".into())
}

/// Where the Worker sources, pinned Wrangler and build bundle live.
#[derive(Clone, Debug)]
pub struct Layout {
    pub worker: PathBuf,
    pub binary: PathBuf,
    pub config: PathBuf,
    pub migrations: PathBuf,
    pub bundle: PathBuf,
    pub version: String,
}

impl Layout {
    /// Find `crates/fullboard/worker` above `start` and verify the Wrangler
    /// binary against the version pinned in the Worker `package.json`.
    pub fn discover(start: &Path) -> Result<Self> {
        let start = fs::canonicalize(start)?;
        let worker = start
            .ancestors()
            .find_map(|directory| {
                let candidate = directory.join("crates/fullboard/worker");
                if candidate.join("wrangler.toml").is_file() {
                    return Some(candidate);
                }
                (directory.file_name().is_some_and(|name| name == "worker")
                    && directory.join("wrangler.toml").is_file())
                .then(|| directory.to_path_buf())
            })
            .ok_or("could not find crates/fullboard/worker above the harness")?;
        let pin = pinned_version(&worker)?;
        let binary = locate_wrangler(&worker)?;
        let version = wrangler_version(&binary)?;
        if version != pin {
            return Err(format!(
                "local harness requires wrangler {pin} (crates/fullboard/worker/package.json), \
                 found {version} at {}",
                binary.display()
            )
            .into());
        }
        Ok(Self {
            config: worker.join("wrangler.toml"),
            migrations: worker.join("migrations"),
            bundle: worker.join("build"),
            worker,
            binary,
            version,
        })
    }
}

fn pinned_version(worker: &Path) -> Result<String> {
    let package: Value = serde_json::from_reader(File::open(worker.join("package.json"))?)?;
    package
        .pointer("/devDependencies/wrangler")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| "crates/fullboard/worker/package.json does not pin wrangler".into())
}

fn locate_wrangler(worker: &Path) -> Result<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(binary) = env::var_os("FULLBOARD_WRANGLER") {
        candidates.push(PathBuf::from(binary));
    }
    candidates.push(worker.join("node_modules/.bin/wrangler"));
    if let Some(path) = env::var_os("PATH") {
        candidates.extend(env::split_paths(&path).map(|directory| directory.join("wrangler")));
    }
    let binary = candidates
        .into_iter()
        .find(|candidate| candidate.is_file())
        .ok_or("no wrangler binary found; run npm install in crates/fullboard/worker")?;
    fs::canonicalize(binary).map_err(Into::into)
}

fn wrangler_version(binary: &Path) -> Result<String> {
    let output = Command::new(binary).arg("--version").env("NO_COLOR", "1").output()?;
    if !output.status.success() {
        return Err(format!("{} --version failed with {}", binary.display(), output.status).into());
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let version = stdout
        .split_ascii_whitespace()
        .find(|token| {
            !token.is_empty()
                && token.chars().any(|character| character.is_ascii_digit())
                && token.chars().all(|character| character.is_ascii_digit() || character == '.')
        })
        .ok_or_else(|| format!("{} --version printed no version", binary.display()))?;
    Ok(version.to_owned())
}

/// One seed applied after the migrations and before the Worker boots.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum Seed {
    /// A `.sql` file executed with `wrangler d1 execute`.
    Sql { path: PathBuf },
    /// A `.jsonl` import converted by the migration importer, then executed.
    Import { command: String, source: PathBuf },
}

impl Seed {
    fn validate(&self) -> Result<()> {
        match self {
            Self::Sql { path } => {
                if !path.is_file() {
                    return Err(format!("seed SQL {} does not exist", path.display()).into());
                }
            }
            Self::Import { command, source } => {
                if command.is_empty() || !command.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-') {
                    return Err("import seed needs an importer command such as users-sql".into());
                }
                if !source.is_file() {
                    return Err(format!("seed import {} does not exist", source.display()).into());
                }
            }
        }
        Ok(())
    }
}

/// What a ready harness exposes. Serialize it for structured proof output.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HarnessReport {
    pub status: String,
    pub base_url: String,
    pub port: u16,
    pub health_path: String,
    pub health_status: u16,
    pub bundle: String,
    pub config: String,
    pub state: String,
    pub log: String,
    pub wrangler: String,
    pub wrangler_version: String,
    pub migrations: usize,
    pub seeds: usize,
    pub vars: BTreeMap<String, String>,
    pub kept: bool,
    pub startup_ms: u64,
    pub pid: u32,
}

pub struct Harness {
    child: Option<Child>,
    report: HarnessReport,
    scratch: Scratch,
    log: PathBuf,
}

impl Harness {
    pub fn report(&self) -> &HarnessReport {
        &self.report
    }

    pub fn base_url(&self) -> &str {
        &self.report.base_url
    }

    pub fn url(&self, path: &str) -> String {
        let path = if path.starts_with('/') { path.to_owned() } else { format!("/{path}") };
        format!("{}{path}", self.report.base_url)
    }

    pub fn state_dir(&self) -> &Path {
        &self.scratch.path
    }

    pub fn log_path(&self) -> &Path {
        &self.log
    }

    pub fn logs(&self) -> Result<String> {
        Ok(fs::read_to_string(&self.log)?)
    }

    pub fn json(&self) -> Result<String> {
        Ok(serde_json::to_string(&self.report)?)
    }

    /// Stop the Worker, its workerd child and, unless `--keep` was set, remove
    /// the whole harness state directory.
    pub fn stop(mut self) -> Result<()> {
        if let Some(mut child) = self.child.take() {
            terminate(&mut child)?;
        }
        Ok(())
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = terminate(&mut child);
        }
    }
}

/// Builder for a self-contained local Worker: pinned Wrangler, fresh state,
/// applied migrations, seeds, an ephemeral port and a health-waited Worker.
pub struct HarnessBuilder {
    layout: Layout,
    root: Option<PathBuf>,
    keep: bool,
    seeds: Vec<Seed>,
    importer: Option<PathBuf>,
    port: Option<u16>,
    health_path: String,
    startup_timeout: Duration,
    vars: BTreeMap<String, String>,
    migrate: bool,
    database: String,
}

impl HarnessBuilder {
    pub fn new() -> Result<Self> {
        let start = option_env!("CARGO_MANIFEST_DIR").map(PathBuf::from).unwrap_or(env::current_dir()?);
        Ok(Self::from_layout(Layout::discover(&start)?))
    }

    pub fn from_layout(layout: Layout) -> Self {
        Self {
            layout,
            root: None,
            keep: false,
            seeds: Vec::new(),
            importer: None,
            port: None,
            health_path: DEFAULT_HEALTH_PATH.to_owned(),
            startup_timeout: DEFAULT_STARTUP_TIMEOUT,
            vars: BTreeMap::new(),
            migrate: true,
            database: DEFAULT_DATABASE.to_owned(),
        }
    }

    /// Keep the state directory, migrations database and logs for debugging.
    pub fn keep(mut self, keep: bool) -> Self {
        self.keep = keep;
        self
    }

    /// Use an explicit harness root; it must be absent or empty.
    pub fn root(mut self, root: impl Into<PathBuf>) -> Self {
        self.root = Some(root.into());
        self
    }

    pub fn bundle(mut self, bundle: impl Into<PathBuf>) -> Self {
        self.layout.bundle = bundle.into();
        self
    }

    pub fn config(mut self, config: impl Into<PathBuf>) -> Self {
        self.layout.config = config.into();
        self
    }

    pub fn migrations(mut self, migrations: impl Into<PathBuf>) -> Self {
        self.layout.migrations = migrations.into();
        self
    }

    pub fn seed_sql(mut self, path: impl Into<PathBuf>) -> Self {
        self.seeds.push(Seed::Sql { path: path.into() });
        self
    }

    pub fn seed_import(mut self, command: impl Into<String>, source: impl Into<PathBuf>) -> Self {
        self.seeds.push(Seed::Import { command: command.into(), source: source.into() });
        self
    }

    pub fn importer(mut self, importer: impl Into<PathBuf>) -> Self {
        self.importer = Some(importer.into());
        self
    }

    pub fn port(mut self, port: u16) -> Self {
        self.port = Some(port);
        self
    }

    pub fn health_path(mut self, path: &str) -> Self {
        self.health_path = path.to_owned();
        self
    }

    pub fn startup_timeout(mut self, timeout: Duration) -> Self {
        self.startup_timeout = timeout;
        self
    }

    pub fn var(mut self, key: &str, value: &str) -> Self {
        self.vars.insert(key.to_owned(), value.to_owned());
        self
    }

    pub fn skip_migrations(mut self) -> Self {
        self.migrate = false;
        self
    }

    pub fn database(mut self, database: &str) -> Self {
        self.database = database.to_owned();
        self
    }

    pub fn build(self) -> Result<Harness> {
        self.validate()?;
        let scratch = Scratch::create(self.root.as_deref(), self.keep)?;
        let root = scratch.path.clone();
        match self.assemble(&root) {
            Ok((child, report)) => Ok(Harness { child: Some(child), report, scratch, log: root.join("harness.log") }),
            Err(error) => {
                if self.keep {
                    Err(format!("{error}\nharness state kept at {}", root.display()).into())
                } else {
                    Err(error)
                }
            }
        }
    }

    fn validate(&self) -> Result<()> {
        if !self.layout.config.is_file() {
            return Err(format!("Wrangler config {} does not exist", self.layout.config.display()).into());
        }
        if !self.layout.bundle.is_dir() {
            return Err(format!(
                "worker bundle {} is missing; build it before running the harness",
                self.layout.bundle.display()
            )
            .into());
        }
        if !self.layout.bundle.join("index.js").is_file() {
            return Err(format!("worker bundle {} is missing index.js", self.layout.bundle.display()).into());
        }
        if self.migrate && !self.layout.migrations.is_dir() {
            return Err(format!("migrations directory {} does not exist", self.layout.migrations.display()).into());
        }
        if !self.health_path.starts_with('/') || !self.health_path.bytes().all(|byte| byte.is_ascii_graphic()) {
            return Err("harness health path must be an absolute HTTP path".into());
        }
        if self.startup_timeout.is_zero() {
            return Err("harness startup timeout must be non-zero".into());
        }
        for (key, value) in &self.vars {
            if key.is_empty()
                || !key.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
                || value.contains(['\r', '\n'])
            {
                return Err(format!("invalid harness variable {key}").into());
            }
        }
        for seed in &self.seeds {
            seed.validate()?;
        }
        if self.seeds.iter().any(|seed| matches!(seed, Seed::Import { .. })) {
            let importer = self.importer_path()?;
            if !importer.is_file() {
                return Err(format!("migration importer {} does not exist", importer.display()).into());
            }
        }
        if let Some(port) = self.port {
            if port == 0 || !port_available(port) {
                return Err(format!("harness port {port} is already in use").into());
            }
        }
        Ok(())
    }

    fn assemble(&self, root: &Path) -> Result<(Child, HarnessReport)> {
        let started = Instant::now();
        let state = root.join("state");
        let work = root.join("work");
        let seed_dir = root.join("seeds");
        let log = root.join("harness.log");
        for directory in [&state, &work, &seed_dir] {
            fs::create_dir_all(directory)?;
        }
        File::create(&log)?;
        let wrangler =
            LocalWrangler::new(utf8_path(&self.layout.binary)?, utf8_path(&self.layout.config)?, utf8_path(&state)?)?
                .with_workdir(&work)?
                .with_database(&self.database);
        let migrations = if self.migrate { self.apply_migrations(&wrangler, &log)? } else { 0 };
        for (index, seed) in self.seeds.iter().enumerate() {
            self.apply_seed(seed, index, &wrangler, &work, &seed_dir, &log)?;
        }
        let port = match self.port {
            Some(port) => port,
            None => free_port()?,
        };
        let mut command = wrangler.command(&[
            "dev",
            "--no-bundle",
            "--ip",
            "127.0.0.1",
            "--port",
            &port.to_string(),
            "--inspector-port",
            "0",
            "--show-interactive-dev-session=false",
        ]);
        for (key, value) in &self.vars {
            command.arg("--var").arg(format!("{key}:{value}"));
        }
        command
            .env("CI", "1")
            .env("NO_COLOR", "1")
            .env("WRANGLER_SEND_METRICS", "false")
            .env_remove("CLOUDFLARE_API_TOKEN")
            .env_remove("CLOUDFLARE_API_KEY")
            .env_remove("CLOUDFLARE_EMAIL")
            .env_remove("CLOUDFLARE_ACCOUNT_ID")
            .stdin(Stdio::null());
        let mut log_file = OpenOptions::new().create(true).append(true).open(&log)?;
        command.stdout(Stdio::from(log_file.try_clone()?)).stderr(Stdio::from(log_file));
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        append_log(
            &log,
            format!("$ wrangler dev --port {port} --config {}\n", self.layout.config.display()).as_bytes(),
        )?;
        let mut child = command.spawn()?;
        let pid = child.id();
        let health_status = match wait_healthy(&mut child, port, &self.health_path, self.startup_timeout, &log) {
            Ok(status) => status,
            Err(error) => {
                let _ = terminate(&mut child);
                return Err(error);
            }
        };
        let report = HarnessReport {
            status: "ready".to_owned(),
            base_url: format!("http://127.0.0.1:{port}"),
            port,
            health_path: self.health_path.clone(),
            health_status,
            bundle: self.layout.bundle.display().to_string(),
            config: self.layout.config.display().to_string(),
            state: state.display().to_string(),
            log: log.display().to_string(),
            wrangler: self.layout.binary.display().to_string(),
            wrangler_version: self.layout.version.clone(),
            migrations,
            seeds: self.seeds.len(),
            vars: self.vars.clone(),
            kept: self.keep,
            startup_ms: started.elapsed().as_millis() as u64,
            pid,
        };
        Ok((child, report))
    }

    fn apply_migrations(&self, wrangler: &LocalWrangler, log: &Path) -> Result<usize> {
        let count = fs::read_dir(&self.layout.migrations)?
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.path().extension().is_some_and(|extension| extension == "sql"))
            .count();
        let mut command = wrangler.command(&["d1", "migrations", "apply", wrangler.database(), "-y"]);
        command.env("CI", "1").env("NO_COLOR", "1");
        run_logged(log, &format!("d1 migrations apply {} ({} file(s))", wrangler.database(), count), command)?;
        Ok(count)
    }

    fn apply_seed(
        &self,
        seed: &Seed,
        index: usize,
        wrangler: &LocalWrangler,
        work: &Path,
        seed_dir: &Path,
        log: &Path,
    ) -> Result<()> {
        match seed {
            Seed::Sql { path } => {
                self.execute_sql(wrangler, path, log, &format!("seed {} {}", index + 1, path.display()))
            }
            Seed::Import { command, source } => {
                let importer = self.importer_path()?;
                let generated = seed_dir.join(format!("seed-{}.sql", index + 1));
                append_log(log, format!("$ {} {command} < {}\n", importer.display(), source.display()).as_bytes())?;
                let output = Command::new(&importer)
                    .arg(command)
                    .current_dir(work)
                    .stdin(Stdio::from(File::open(source)?))
                    .stdout(Stdio::from(File::create(&generated)?))
                    .stderr(Stdio::piped())
                    .output()?;
                append_log(log, &output.stderr)?;
                if !output.status.success() {
                    return Err(format!(
                        "importer {command} failed with {}\n{}",
                        output.status,
                        tail_text(&String::from_utf8_lossy(&output.stderr), MAX_LOG_TAIL)
                    )
                    .into());
                }
                self.execute_sql(wrangler, &generated, log, &format!("import seed {} {command}", index + 1))
            }
        }
    }

    fn execute_sql(&self, wrangler: &LocalWrangler, sql: &Path, log: &Path, label: &str) -> Result<()> {
        let mut command = wrangler.command(&["d1", "execute", wrangler.database(), "--file", utf8_path(sql)?, "-y"]);
        command.env("CI", "1").env("NO_COLOR", "1");
        run_logged(log, label, command)
    }

    fn importer_path(&self) -> Result<PathBuf> {
        if let Some(importer) = &self.importer {
            return Ok(fs::canonicalize(importer)?);
        }
        if let Some(importer) = env::var_os("FULLBOARD_MIGRATION_BIN") {
            return Ok(fs::canonicalize(importer)?);
        }
        let name = if cfg!(windows) { "fullboard-migration.exe" } else { "fullboard-migration" };
        let sibling = env::current_exe()?.with_file_name(name);
        if sibling.is_file() {
            return Ok(sibling);
        }
        Err("no migration importer binary found; set FULLBOARD_MIGRATION_BIN or pass --importer".into())
    }
}

/// Run the harness self-check from CLI arguments. Recognised options:
/// `--keep`, `--json`, `--root DIR`, `--bundle DIR`, `--config FILE`,
/// `--migrations DIR`, `--seed FILE.sql`, `--import COMMAND FILE.jsonl`,
/// `--importer FILE`, `--port PORT`, `--health PATH`, `--timeout-ms MS`,
/// `--database NAME`, `--var KEY=VALUE` and `--no-migrations`.
pub fn run_harness(args: &[String], output: &mut impl Write) -> Result<()> {
    if args.iter().any(|argument| matches!(argument.as_str(), "--help" | "-h")) {
        writeln!(output, "{HARNESS_USAGE}")?;
        return Ok(());
    }
    let invocation = parse_harness_args(args)?;
    let json = invocation.json;
    let keep = invocation.builder.keep;
    let root = invocation.builder.root.as_ref().map(|path| path.display().to_string());
    match invocation.builder.build() {
        Ok(harness) => {
            let report = harness.report().clone();
            if json {
                writeln!(output, "{}", serde_json::to_string(&report)?)?;
            } else {
                writeln!(
                    output,
                    "ready {} in {}ms ({} migrations, {} seeds, state {})",
                    report.base_url, report.startup_ms, report.migrations, report.seeds, report.state
                )?;
            }
            output.flush()?;
            harness.stop()?;
            Ok(())
        }
        Err(error) => {
            if json {
                let failure = serde_json::json!({
                    "status": "failed",
                    "error": error.to_string(),
                    "root": root,
                    "keep": keep,
                });
                writeln!(output, "{failure}")?;
                output.flush()?;
            }
            Err(error)
        }
    }
}

const HARNESS_USAGE: &str = "usage: fullboard-migration harness [--keep] [--json] [--root DIR] \
[--bundle DIR] [--config FILE] [--migrations DIR] [--seed FILE.sql] \
[--import COMMAND FILE.jsonl] [--importer FILE] [--port PORT] [--health PATH] \
[--timeout-ms MS] [--database NAME] [--var KEY=VALUE] [--no-migrations]";

struct HarnessInvocation {
    builder: HarnessBuilder,
    json: bool,
}

fn parse_harness_args(args: &[String]) -> Result<HarnessInvocation> {
    let mut builder = HarnessBuilder::new()?;
    let mut json = false;
    let mut index = 0;
    while index < args.len() {
        let flag = args[index].as_str();
        match flag {
            "--keep" => builder = builder.keep(true),
            "--json" => json = true,
            "--no-migrations" => builder = builder.skip_migrations(),
            "--root" | "--bundle" | "--config" | "--migrations" | "--seed" | "--importer" | "--health"
            | "--database" => {
                index += 1;
                let value = args.get(index).ok_or_else(|| format!("{flag} requires a value"))?;
                builder = match flag {
                    "--root" => builder.root(value),
                    "--bundle" => builder.bundle(value),
                    "--config" => builder.config(value),
                    "--migrations" => builder.migrations(value),
                    "--seed" => builder.seed_sql(value),
                    "--importer" => builder.importer(value),
                    "--health" => builder.health_path(value),
                    _ => builder.database(value),
                };
            }
            "--import" => {
                let command = args.get(index + 1).ok_or("--import requires COMMAND FILE.jsonl")?;
                let source = args.get(index + 2).ok_or("--import requires COMMAND FILE.jsonl")?;
                index += 2;
                builder = builder.seed_import(command, source);
            }
            "--port" => {
                index += 1;
                let value = args.get(index).ok_or("--port requires a value")?;
                builder = builder.port(value.parse::<u16>().map_err(|_| "--port must be a TCP port")?);
            }
            "--timeout-ms" => {
                index += 1;
                let value = args.get(index).ok_or("--timeout-ms requires a value")?;
                let millis = value.parse::<u64>().map_err(|_| "--timeout-ms must be milliseconds")?;
                builder = builder.startup_timeout(Duration::from_millis(millis));
            }
            "--var" => {
                index += 1;
                let value = args.get(index).ok_or("--var requires KEY=VALUE")?;
                let (key, value) = value.split_once('=').ok_or("--var requires KEY=VALUE")?;
                builder = builder.var(key, value);
            }
            _ => return Err(format!("unknown harness option {flag}\n{HARNESS_USAGE}").into()),
        }
        index += 1;
    }
    Ok(HarnessInvocation { builder, json })
}

fn port_available(port: u16) -> bool {
    TcpListener::bind((Ipv4Addr::LOCALHOST, port)).is_ok()
}

fn free_port() -> Result<u16> {
    Ok(TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?.local_addr()?.port())
}

fn wait_healthy(child: &mut Child, port: u16, path: &str, timeout: Duration, log: &Path) -> Result<u16> {
    let agent = ureq::Agent::new_with_config(
        ureq::Agent::config_builder()
            .proxy(None)
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_millis(750)))
            .build(),
    );
    let url = format!("http://127.0.0.1:{port}{path}");
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(status) = child.try_wait()? {
            return Err(format!(
                "local worker exited with {status} before answering {path}\n{}",
                tail_file(log, MAX_LOG_TAIL)
            )
            .into());
        }
        if let Ok(response) = agent.get(&url).call() {
            let status = response.status().as_u16();
            if status < 500 {
                return Ok(status);
            }
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "local worker did not answer {path} within {}ms\n{}",
                timeout.as_millis(),
                tail_file(log, MAX_LOG_TAIL)
            )
            .into());
        }
        thread::sleep(Duration::from_millis(100));
    }
}

/// Kill the Wrangler process group so the workerd children stop with it, then
/// escalate to SIGKILL when teardown outlives the deadline.
///
/// The spawned leader is Wrangler's `bin/wrangler.js` shim. It forwards the
/// signal to the real `cli.js` and exits at once, while `cli.js` and its
/// `workerd` children (same process group, now reparented) keep serving the
/// port during their own teardown. The leader's exit therefore proves nothing:
/// teardown is complete only when no member of the group is left.
fn terminate(child: &mut Child) -> Result<()> {
    let pid = child.id();
    let group = format!("-{pid}");
    if child.try_wait()?.is_some() && !group_alive(&group) {
        return Ok(());
    }
    if !signal_group("-TERM", &group) {
        let _ = child.kill();
    }
    if wait_group(child, &group, DEFAULT_TEARDOWN_TIMEOUT)? {
        return Ok(());
    }
    signal_group("-KILL", &group);
    let _ = child.kill();
    if wait_group(child, &group, DEFAULT_TEARDOWN_TIMEOUT)? {
        return Ok(());
    }
    Err(format!("local worker process group {pid} survived SIGKILL").into())
}

fn signal_group(signal: &str, group: &str) -> bool {
    Command::new("kill")
        .args([signal, "--", group])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

fn group_alive(group: &str) -> bool {
    signal_group("-0", group)
}

/// Reap the leader and wait until its whole process group is gone.
fn wait_group(child: &mut Child, group: &str, timeout: Duration) -> Result<bool> {
    let deadline = Instant::now() + timeout;
    loop {
        if child.try_wait()?.is_some() && !group_alive(group) {
            return Ok(true);
        }
        if Instant::now() >= deadline {
            return Ok(false);
        }
        thread::sleep(Duration::from_millis(50));
    }
}

fn run_logged(log: &Path, label: &str, mut command: Command) -> Result<()> {
    let output = command.output()?;
    append_log(log, format!("$ {label}\n").as_bytes())?;
    append_log(log, &output.stdout)?;
    append_log(log, &output.stderr)?;
    if !output.status.success() {
        return Err(format!(
            "{label} failed with {}\n{}",
            output.status,
            tail_text(&String::from_utf8_lossy(&[output.stdout, output.stderr].concat()), MAX_LOG_TAIL)
        )
        .into());
    }
    Ok(())
}

fn append_log(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut log = OpenOptions::new().create(true).append(true).open(path)?;
    log.write_all(bytes)?;
    if !bytes.ends_with(b"\n") {
        log.write_all(b"\n")?;
    }
    Ok(())
}

fn tail_file(path: &Path, lines: usize) -> String {
    fs::read_to_string(path).map_or_else(|_| String::new(), |text| tail_text(&text, lines))
}

fn tail_text(text: &str, lines: usize) -> String {
    let mut tail: Vec<&str> = text.lines().rev().take(lines).collect();
    tail.reverse();
    let mut joined = tail.join("\n");
    let limit = 8_192;
    if joined.len() > limit {
        let start = joined.len() - limit;
        joined = joined.get(start..).unwrap_or(&joined).to_owned();
    }
    joined
}

/// A harness root: either a temporary directory or an explicit empty one.
struct Scratch {
    path: PathBuf,
    temporary: Option<tempfile::TempDir>,
    keep: bool,
}

impl Scratch {
    fn create(explicit: Option<&Path>, keep: bool) -> Result<Self> {
        if let Some(path) = explicit {
            if path.exists() && fs::read_dir(path)?.next().is_some() {
                return Err(format!("harness root {} must be absent or empty", path.display()).into());
            }
            fs::create_dir_all(path)?;
            return Ok(Self { path: fs::canonicalize(path)?, temporary: None, keep });
        }
        let temporary = tempfile::Builder::new().prefix("fullboard-harness-").tempdir()?;
        Ok(Self { path: fs::canonicalize(temporary.path())?, temporary: Some(temporary), keep })
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        if self.keep {
            if let Some(temporary) = self.temporary.take() {
                let _ = temporary.keep();
            }
            return;
        }
        if let Some(temporary) = self.temporary.take() {
            drop(temporary);
        } else {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        net::TcpListener,
        os::unix::fs::PermissionsExt,
        sync::{Mutex, MutexGuard},
    };

    use serde_json::json;

    use super::*;

    static HARNESS: Mutex<()> = Mutex::new(());

    fn harness_lock() -> MutexGuard<'static, ()> {
        HARNESS.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    const FIXTURE_JS: &str = r#"export default {
  async fetch(request, env) {
    const url = new URL(request.url);
    if (url.pathname === "/v1/health") {
      return new Response(JSON.stringify({ status: "ok" }), {
        headers: { "content-type": "application/json" },
      });
    }
    const row = await env.PLATFORM.prepare("SELECT COUNT(*) AS count FROM harness_seed").first();
    return new Response(JSON.stringify({ path: url.pathname, seeded: row.count }), {
      headers: { "content-type": "application/json" },
    });
  },
};
"#;

    fn fixture_project(root: &Path) -> (PathBuf, PathBuf, PathBuf) {
        let project = root.join("project");
        let bundle = project.join("build");
        let migrations = project.join("migrations");
        fs::create_dir_all(&bundle).unwrap();
        fs::create_dir_all(&migrations).unwrap();
        fs::write(bundle.join("index.js"), FIXTURE_JS).unwrap();
        fs::write(
            project.join("wrangler.toml"),
            "name = \"fullboard-harness-fixture\"\n\
             main = \"build/index.js\"\n\
             compatibility_date = \"2026-11-19\"\n\
             \n\
             [[d1_databases]]\n\
             binding = \"PLATFORM\"\n\
             database_name = \"fullboard-platform-local\"\n\
             database_id = \"00000000-0000-0000-0000-000000000000\"\n\
             migrations_dir = \"migrations\"\n",
        )
        .unwrap();
        fs::write(migrations.join("0001_harness.sql"), "CREATE TABLE harness_seed(value TEXT NOT NULL);\n").unwrap();
        (bundle, project.join("wrangler.toml"), migrations)
    }

    fn builder(bundle: &Path, config: &Path, migrations: &Path) -> Result<HarnessBuilder> {
        Ok(HarnessBuilder::new()?.bundle(bundle).config(config).migrations(migrations))
    }

    fn agent() -> ureq::Agent {
        ureq::Agent::new_with_config(
            ureq::Agent::config_builder()
                .proxy(None)
                .http_status_as_error(false)
                .timeout_global(Some(Duration::from_secs(10)))
                .build(),
        )
    }

    fn get(url: &str) -> Result<(u16, Value)> {
        let mut response = agent().get(url).call()?;
        let status = response.status().as_u16();
        let bytes = response.body_mut().read_to_vec()?;
        Ok((status, if bytes.is_empty() { Value::Null } else { serde_json::from_slice(&bytes)? }))
    }

    fn wait_for_free_port(port: u16) -> bool {
        for _ in 0..60 {
            if port_available(port) {
                return true;
            }
            thread::sleep(Duration::from_millis(50));
        }
        false
    }

    #[test]
    fn harness_locates_the_pinned_wrangler() -> Result<()> {
        let layout = Layout::discover(Path::new(env!("CARGO_MANIFEST_DIR")))?;
        assert_eq!(layout.version, WRANGLER_VERSION);
        assert!(layout.binary.is_file());
        assert!(layout.config.ends_with("crates/fullboard/worker/wrangler.toml"));
        assert!(layout.migrations.ends_with("crates/fullboard/worker/migrations"));
        Ok(())
    }

    #[test]
    fn harness_starts_health_waits_seeds_and_stops() -> Result<()> {
        let _guard = harness_lock();
        let fixtures = tempfile::tempdir()?;
        let (bundle, config, migrations) = fixture_project(fixtures.path());
        let sql = fixtures.path().join("seed.sql");
        fs::write(&sql, "INSERT INTO harness_seed(value) VALUES ('sql');\n")?;
        let jsonl = fixtures.path().join("seed.jsonl");
        fs::write(&jsonl, "{\"ignored\":true}\n")?;
        let importer = fixtures.path().join("importer.sh");
        fs::write(
            &importer,
            "#!/bin/sh\ncat >/dev/null\nprintf \"INSERT INTO harness_seed(value) VALUES ('import');\\n\"\n",
        )?;
        fs::set_permissions(&importer, fs::Permissions::from_mode(0o755))?;
        let root = fixtures.path().join("harness");
        let harness = builder(&bundle, &config, &migrations)?
            .root(root.clone())
            .seed_sql(sql.clone())
            .seed_import("fixture-sql", jsonl.clone())
            .importer(importer.clone())
            .startup_timeout(Duration::from_secs(60))
            .build()?;
        let report = harness.report().clone();
        assert_eq!(report.status, "ready");
        assert_eq!(report.migrations, 1);
        assert_eq!(report.seeds, 2);
        assert_eq!(report.wrangler_version, WRANGLER_VERSION);
        assert_eq!(report.health_status, 200);
        assert!(report.startup_ms > 0);
        assert!(harness.state_dir().is_dir());
        assert!(harness.logs()?.contains("d1 migrations apply"));
        let structured: Value = serde_json::from_str(&harness.json()?)?;
        assert_eq!(structured["baseUrl"], json!(report.base_url));
        assert_eq!(structured["port"], json!(report.port));
        assert_eq!(structured["kept"], json!(false));

        let (status, health) = get(&harness.url("/v1/health"))?;
        assert_eq!(status, 200);
        assert_eq!(health["status"], json!("ok"));
        let (status, seeded) = get(&harness.url("/seeded"))?;
        assert_eq!(status, 200);
        assert_eq!(seeded["seeded"], json!(2));

        let port = report.port;
        harness.stop()?;
        assert!(!root.exists(), "harness state was not cleaned up");
        assert!(wait_for_free_port(port), "the harness port stayed bound after stop");
        Ok(())
    }

    #[test]
    fn harness_rejects_an_occupied_port() -> Result<()> {
        let fixtures = tempfile::tempdir()?;
        let (bundle, config, migrations) = fixture_project(fixtures.path());
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let port = listener.local_addr()?.port();
        let error = builder(&bundle, &config, &migrations)?.port(port).build().err().expect("build must fail");
        assert!(error.to_string().contains("already in use"), "unexpected error: {error}");
        drop(listener);
        Ok(())
    }

    #[test]
    fn harness_rejects_a_missing_bundle() -> Result<()> {
        let fixtures = tempfile::tempdir()?;
        let (bundle, config, migrations) = fixture_project(fixtures.path());
        let root = fixtures.path().join("harness");
        let error = builder(&bundle.join("missing"), &config, &migrations)?
            .root(root.clone())
            .build()
            .err()
            .expect("build must fail");
        assert!(error.to_string().contains("worker bundle"), "unexpected error: {error}");
        assert!(!root.exists(), "a missing bundle created the harness root");
        Ok(())
    }

    #[test]
    fn harness_cleans_up_after_failed_migrations_and_keeps_on_request() -> Result<()> {
        let fixtures = tempfile::tempdir()?;
        let (bundle, config, migrations) = fixture_project(fixtures.path());
        fs::write(migrations.join("0001_harness.sql"), "CREATE TABLE broken (;\n")?;

        let cleaned = fixtures.path().join("cleaned");
        let error =
            builder(&bundle, &config, &migrations)?.root(cleaned.clone()).build().err().expect("build must fail");
        assert!(error.to_string().contains("migrations apply"), "unexpected error: {error}");
        assert!(!cleaned.exists(), "a failed migration left its state directory behind");

        let kept = fixtures.path().join("kept");
        let error = builder(&bundle, &config, &migrations)?
            .root(kept.clone())
            .keep(true)
            .build()
            .err()
            .expect("build must fail");
        assert!(error.to_string().contains("harness state kept at"), "unexpected error: {error}");
        assert!(kept.is_dir(), "--keep did not retain the state directory");
        let log = fs::read_to_string(kept.join("harness.log"))?;
        assert!(log.contains("d1 migrations apply"), "the retained log has no migration output");
        fs::remove_dir_all(&kept)?;
        Ok(())
    }

    #[test]
    fn harness_parses_debug_and_json_options() -> Result<()> {
        let args: Vec<String> = [
            "--keep",
            "--json",
            "--root",
            "/tmp/fullboard-harness-options",
            "--seed",
            "seed.sql",
            "--import",
            "users-sql",
            "users.jsonl",
            "--var",
            "APP_LOCALE=en",
            "--port",
            "8080",
            "--timeout-ms",
            "1500",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        let invocation = parse_harness_args(&args)?;
        assert!(invocation.json);
        assert!(invocation.builder.keep);
        assert_eq!(invocation.builder.root.as_deref(), Some(Path::new("/tmp/fullboard-harness-options")));
        assert_eq!(invocation.builder.port, Some(8080));
        assert_eq!(invocation.builder.startup_timeout, Duration::from_millis(1500));
        assert_eq!(invocation.builder.vars.get("APP_LOCALE").map(String::as_str), Some("en"));
        assert_eq!(
            invocation.builder.seeds,
            vec![
                Seed::Sql { path: PathBuf::from("seed.sql") },
                Seed::Import { command: "users-sql".to_owned(), source: PathBuf::from("users.jsonl") },
            ]
        );
        assert!(parse_harness_args(&["--unknown".to_owned()]).is_err());
        assert!(parse_harness_args(&["--port".to_owned()]).is_err());
        Ok(())
    }
}
