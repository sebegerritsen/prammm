//! Chat with a language model through the OpenAI-compatible API, with JSON answers.
//!
//! The local engine starts llama.cpp's `llama-server` (installed next to Prammm in `llama/`)
//! on a free localhost port with a random key, and stops it when the summary is done.
//! The server engine talks to an OpenAI-compatible server the user runs or is given.

use std::collections::hash_map::RandomState;
use std::fs::File;
use std::hash::{BuildHasher, Hasher};
use std::io::{Read, Seek, SeekFrom, Write};
use std::net::TcpListener;
#[cfg(windows)]
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use log::{info, warn};
use serde_json::{Value, json};
#[cfg(windows)]
use windows::Win32::Foundation::{CloseHandle, HANDLE};
#[cfg(windows)]
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject,
};
#[cfg(windows)]
use windows::core::PCWSTR;

use crate::config::{SummaryConfig, SummaryEngine};
use crate::paths;
use crate::platform::{Background, exe_name};

/// How long the local server may take to load the model.
const START_TIMEOUT: Duration = Duration::from_secs(180);

pub struct Llm {
    agent: ureq::Agent,
    base_url: String,
    model: String,
    api_key: Option<String>,
    /// The name stored with the summary.
    pub label: String,
    /// Kept alive while the client is; dropping it stops the server.
    _server: Option<LocalServer>,
}

impl Llm {
    /// Connects to the configured engine; for the local engine this starts the server.
    pub fn start(config: &SummaryConfig) -> Result<Self> {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_connect(Some(Duration::from_secs(5)))
            .timeout_global(Some(Duration::from_secs(30 * 60)))
            .http_status_as_error(false)
            .build()
            .into();
        match config.engine {
            SummaryEngine::Local => {
                let model = model_path(config);
                let server = LocalServer::start(&model, config, &agent)?;
                Ok(Self {
                    agent,
                    base_url: format!("http://127.0.0.1:{}/v1", server.port),
                    model: "local".into(),
                    api_key: Some(server.key.clone()),
                    label: model_label(&model),
                    _server: Some(server),
                })
            }
            SummaryEngine::Server => {
                let api_key = match config.api_key_env.trim() {
                    "" => None,
                    var => Some(std::env::var(var).with_context(|| {
                        format!("the environment variable {var} (api_key_env) is not set")
                    })?),
                };
                Ok(Self {
                    agent,
                    base_url: config.url.trim_end_matches('/').to_string(),
                    model: config.model.clone(),
                    api_key,
                    label: config.model.clone(),
                    _server: None,
                })
            }
        }
    }

    /// One non-streaming chat turn whose answer is JSON in `schema`.
    pub fn chat(&self, system: &str, user: &str, schema: Value) -> Result<Value> {
        let body = request_body(&self.model, system, user, schema);
        let mut request = self
            .agent
            .post(format!("{}/chat/completions", self.base_url))
            .header("Content-Type", "application/json");
        if let Some(key) = &self.api_key {
            request = request.header("Authorization", &format!("Bearer {key}"));
        }
        let mut response = request
            .send(body.to_string())
            .map_err(|e| anyhow!("the summary model is not reachable at {} ({e})", self.base_url))?;
        let status = response.status();
        let text = response.body_mut().read_to_string()?;
        if !status.is_success() {
            let message = serde_json::from_str::<Value>(&text)
                .ok()
                .and_then(|v| {
                    v["error"]["message"]
                        .as_str()
                        .or(v["error"].as_str())
                        .map(str::to_string)
                })
                .unwrap_or(text);
            bail!("the summary model answered HTTP {status}: {message}");
        }
        let reply: Value = serde_json::from_str(&text).context("the model sent invalid JSON")?;
        let content = reply["choices"][0]["message"]["content"]
            .as_str()
            .context("the model's reply has no message")?;
        parse_answer(content)
    }
}

pub fn request_body(model: &str, system: &str, user: &str, schema: Value) -> Value {
    json!({
        "model": model,
        "stream": false,
        "temperature": 0.3,
        "response_format": {
            "type": "json_schema",
            "json_schema": { "name": "answer", "strict": true, "schema": schema }
        },
        // Qwen3.5 thinks by default; a summary doesn't need it. Servers that don't know
        // this field ignore it.
        "chat_template_kwargs": { "enable_thinking": false },
        "messages": [
            { "role": "system", "content": system },
            { "role": "user", "content": user }
        ]
    })
}

/// The JSON in a model's answer, after any thinking block or code fence around it.
pub fn parse_answer(content: &str) -> Result<Value> {
    let mut text = content.trim();
    if let Some(end) = text.find("</think>") {
        text = text[end + "</think>".len()..].trim();
    }
    let text = text
        .trim_start_matches("```json")
        .trim_start_matches("```")
        .trim_end_matches("```")
        .trim();
    serde_json::from_str(text).context("the model's answer is not the JSON asked for")
}

/// The model file: a full path, or a name in the models folder.
pub fn model_path(config: &SummaryConfig) -> PathBuf {
    let file = Path::new(&config.model_file);
    if file.is_absolute() {
        file.to_path_buf()
    } else {
        paths::models_dir().join(file)
    }
}

fn model_label(model: &Path) -> String {
    model
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "local model".into())
}

/// `llama/llama-server(.exe)` next to the prammm program.
pub fn server_exe() -> Result<PathBuf> {
    let exe = std::env::current_exe().context("cannot find the prammm program")?;
    Ok(exe
        .parent()
        .context("the prammm program has no folder")?
        .join("llama")
        .join(exe_name("llama-server")))
}

/// How to reinstall what is missing.
const REINSTALL: &str = if cfg!(windows) {
    "run scripts\\install.ps1 again"
} else {
    "choose Download models in Prammm's menu"
};

/// One way to run llama-server. When it stops while loading the model, the next way is tried.
struct Attempt {
    /// For the log: what is different from the normal way.
    name: &'static str,
    env: &'static [(&'static str, &'static str)],
    cpu_only: bool,
}

/// llama.cpp compiles its Metal kernels on the user's Mac, so a llama.cpp build can fail on an
/// older macOS or a newer chip than it was tested on. The bfloat and tensor kernels are the
/// usual ones to fail, and the model runs on the GPU without them. The processor always works,
/// only slower.
const ATTEMPTS: &[Attempt] = &[
    Attempt { name: "normal", env: &[], cpu_only: false },
    #[cfg(target_os = "macos")]
    Attempt {
        name: "without the newest GPU functions",
        env: &[("GGML_METAL_BF16_DISABLE", "1"), ("GGML_METAL_TENSOR_DISABLE", "1")],
        cpu_only: false,
    },
    Attempt {
        name: "on the processor",
        // No Metal devices: with one, its kernels are compiled even if it isn't used.
        env: &[("GGML_METAL_DEVICES", "0")],
        cpu_only: true,
    },
];

/// Why a start failed.
enum StartError {
    /// llama-server stopped by itself; another way to run it may work.
    Stopped(anyhow::Error),
    Other(anyhow::Error),
}

impl<E: Into<anyhow::Error>> From<E> for StartError {
    fn from(e: E) -> Self {
        Self::Other(e.into())
    }
}

/// llama-server running one model on a localhost port, stopped on drop.
struct LocalServer {
    child: Child,
    guard: Option<LifetimeGuard>,
    port: u16,
    key: String,
}

impl LocalServer {
    fn start(model: &Path, config: &SummaryConfig, agent: &ureq::Agent) -> Result<Self> {
        let exe = server_exe()?;
        if !exe.is_file() {
            bail!("llama-server is not installed ({}); {REINSTALL}", exe.display());
        }
        if !model.is_file() {
            bail!(
                "the summary model is missing ({}); {REINSTALL}, or set model_file under \
                 [summary] in the settings",
                model.display()
            );
        }
        let log_path = paths::local_dir().join("logs").join("llama-server.log");
        if let Some(dir) = log_path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        File::create(&log_path)?;

        let mut first_error = None;
        for attempt in ATTEMPTS {
            match Self::start_attempt(&exe, model, config, agent, &log_path, attempt) {
                Ok(server) => return Ok(server),
                Err(StartError::Other(e)) => return Err(e),
                Err(StartError::Stopped(e)) => {
                    warn!("summary: llama-server ({}): {e:#}", attempt.name);
                    // The first error is the one to solve; the later ways are only a way around it.
                    first_error.get_or_insert(e);
                }
            }
        }
        Err(first_error.unwrap_or_else(|| anyhow!("llama-server did not start")))
    }

    fn start_attempt(
        exe: &Path,
        model: &Path,
        config: &SummaryConfig,
        agent: &ureq::Agent,
        log_path: &Path,
        attempt: &Attempt,
    ) -> Result<Self, StartError> {
        let port = free_port()?;
        let key = random_key();
        // One log for all attempts, so the first failure stays readable.
        let mut log = File::options().append(true).open(log_path)?;
        writeln!(log, "--- {}", attempt.name)?;
        let log_start = log.metadata()?.len();

        let mut command = Command::new(exe);
        command
            .arg("--model")
            .arg(model)
            .args(["--host", "127.0.0.1", "--port", &port.to_string()])
            .args(["--api-key", &key])
            .args(["--ctx-size", &config.num_ctx.to_string()])
            .args(["--parallel", "1", "--jinja"]);
        command.envs(attempt.env.iter().copied());
        if attempt.cpu_only {
            command.args(["--device", "none"]);
        } else if let Some(layers) = config.gpu_layers {
            command.args(["--n-gpu-layers", &layers.to_string()]);
        }
        let child = command
            .hidden_low_priority()
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log)
            .spawn()
            .with_context(|| format!("cannot start {}", exe.display()))?;
        let guard = kill_with_us(&child);
        let mut server = Self { child, guard, port, key };

        let started = Instant::now();
        loop {
            if let Some(status) = server.child.try_wait()? {
                return Err(StartError::Stopped(anyhow!(
                    "llama-server stopped while loading the model ({status}): {}",
                    failure_cause(&log_text(log_path, log_start))
                )));
            }
            let health = agent
                .get(format!("http://127.0.0.1:{port}/health"))
                .call();
            if health.is_ok_and(|r| r.status().is_success()) {
                break;
            }
            if started.elapsed() > START_TIMEOUT {
                return Err(StartError::Other(anyhow!(
                    "llama-server did not load the model in {} s: {}",
                    START_TIMEOUT.as_secs(),
                    last_lines(&log_text(log_path, log_start), 5)
                )));
            }
            thread::sleep(Duration::from_millis(500));
        }
        info!(
            "summary: llama-server ready in {:.0} s ({})",
            started.elapsed().as_secs_f64(),
            attempt.name
        );
        Ok(server)
    }
}

impl Drop for LocalServer {
    fn drop(&mut self) {
        if let Err(e) = self.child.kill() {
            warn!("cannot stop llama-server: {e}");
        }
        let _ = self.child.wait();
        if let Some(guard) = self.guard.take() {
            guard.release();
        }
    }
}

/// Windows: a job object that kills the server when Prammm ends.
#[cfg(windows)]
struct LifetimeGuard(HANDLE);

#[cfg(windows)]
impl LifetimeGuard {
    fn release(self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// Puts the server in a job that Windows closes when this process ends, so a crash or a
/// killed prammm.exe never leaves the model in memory.
#[cfg(windows)]
fn kill_with_us(child: &Child) -> Option<LifetimeGuard> {
    unsafe {
        let job = CreateJobObjectW(None, PCWSTR::null()).ok()?;
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let set = SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            &limits as *const _ as *const std::ffi::c_void,
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        );
        let assigned = set.and_then(|_| {
            AssignProcessToJobObject(job, HANDLE(child.as_raw_handle()))
        });
        match assigned {
            Ok(()) => Some(LifetimeGuard(job)),
            Err(e) => {
                warn!("llama-server is not tied to Prammm's lifetime: {e}");
                let _ = CloseHandle(job);
                None
            }
        }
    }
}

/// macOS has no job objects: the server's pid is written down, and a server left by a
/// crashed Prammm is stopped before the next one starts.
#[cfg(unix)]
struct LifetimeGuard(PathBuf);

#[cfg(unix)]
impl LifetimeGuard {
    fn release(self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[cfg(unix)]
fn kill_with_us(child: &Child) -> Option<LifetimeGuard> {
    let path = paths::local_dir().join("llama-server.pid");
    if let Some(old) = std::fs::read_to_string(&path).ok().and_then(|t| t.trim().parse::<u32>().ok()) {
        stop_leftover(old);
    }
    std::fs::write(&path, child.id().to_string()).ok()?;
    Some(LifetimeGuard(path))
}

/// Stops the llama-server of a summary job that was stopped (Quit). On Windows its job
/// object already did.
pub fn stop_server_left_running() {
    #[cfg(unix)]
    {
        let path = paths::local_dir().join("llama-server.pid");
        if let Some(pid) = std::fs::read_to_string(&path).ok().and_then(|t| t.trim().parse::<u32>().ok()) {
            stop_leftover(pid);
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// Stops an llama-server that a crashed Prammm left running (only if it still is one).
#[cfg(unix)]
fn stop_leftover(pid: u32) {
    use sysinfo::{Pid, ProcessesToUpdate, System};
    let mut sys = System::new();
    let pid = Pid::from_u32(pid);
    sys.refresh_processes(ProcessesToUpdate::Some(&[pid]), true);
    if let Some(process) = sys.process(pid)
        && process.name().to_string_lossy().starts_with("llama-server")
    {
        warn!("stopping an llama-server left by an earlier run");
        process.kill();
    }
}

fn free_port() -> Result<u16> {
    let listener = TcpListener::bind("127.0.0.1:0").context("no free localhost port")?;
    Ok(listener.local_addr()?.port())
}

/// 128 random bits, hex. Keeps other programs on this PC from using the server.
fn random_key() -> String {
    (0..2)
        .map(|_| {
            let mut hasher = RandomState::new().build_hasher();
            hasher.write_u128(
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or_default(),
            );
            format!("{:016x}", hasher.finish())
        })
        .collect()
}

/// The server's log from `start` on. The log holds no transcript text.
fn log_text(path: &Path, start: u64) -> String {
    let mut bytes = Vec::new();
    if let Ok(mut file) = File::open(path)
        && file.seek(SeekFrom::Start(start)).is_ok()
    {
        let _ = file.read_to_end(&mut bytes);
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// The first errors in the server's log. llama-server ends with a few lines that only say that
/// loading failed; what went wrong is in the first ones.
fn failure_cause(log: &str) -> String {
    let errors: Vec<&str> = log
        .lines()
        .filter(|l| {
            let l = l.to_lowercase();
            l.contains("error") || l.contains("failed")
        })
        .take(3)
        .map(str::trim)
        .collect();
    if errors.is_empty() { last_lines(log, 5) } else { errors.join(" | ") }
}

/// The end of the server's log, for an error message.
fn last_lines(log: &str, n: usize) -> String {
    let lines: Vec<&str> = log.lines().filter(|l| !l.trim().is_empty()).collect();
    let tail = lines[lines.len().saturating_sub(n)..].join(" | ");
    if tail.is_empty() { "no output".into() } else { tail }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_are_parsed_after_thinking_and_fences() {
        assert_eq!(parse_answer("{\"a\": 1}").unwrap(), json!({ "a": 1 }));
        assert_eq!(
            parse_answer("<think>hmm</think>\n```json\n{\"a\": 2}\n```").unwrap(),
            json!({ "a": 2 })
        );
        assert!(parse_answer("no json").is_err());
    }

    #[test]
    fn the_request_asks_for_json_without_thinking() {
        let body = request_body("m", "sys", "user", json!({ "type": "object" }));
        assert_eq!(body["response_format"]["type"], "json_schema");
        assert_eq!(body["chat_template_kwargs"]["enable_thinking"], false);
        assert_eq!(body["messages"][1]["content"], "user");
    }

    #[test]
    fn the_cause_of_a_failed_start_is_its_first_error() {
        let log = "I loading model\nE failed to build 'unary' library: Error Domain=MTLLibraryErrorDomain\n\
                   E failed to create library\nE failed to initialize the context\n\
                   E failed to load model\nI cleaning up before exit...\n";
        let cause = failure_cause(log);
        assert!(cause.starts_with("E failed to build 'unary' library"));
        assert!(!cause.contains("failed to load model"));
        assert_eq!(failure_cause("one\n\ntwo\n"), "one | two");
        assert_eq!(failure_cause(""), "no output");
    }

    #[test]
    fn the_last_way_to_start_needs_no_gpu() {
        assert!(!ATTEMPTS[0].cpu_only);
        assert!(ATTEMPTS.last().unwrap().cpu_only);
    }

    #[test]
    fn keys_differ() {
        let a = random_key();
        assert_eq!(a.len(), 32);
        assert_ne!(a, random_key());
    }

    #[test]
    fn a_relative_model_file_is_in_the_models_folder() {
        let config = SummaryConfig::default();
        assert!(model_path(&config).ends_with(crate::config::DEFAULT_MODEL_FILE));
    }
}
