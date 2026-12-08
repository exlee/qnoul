use std::io::Read;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use clap::{ArgGroup, Parser};
use qnoul::{Format, Mode};
use serde_json::Value;

/// Ask TypeSafe AI noul or choice questions read as CSV or JSON rows.
#[derive(Parser)]
#[command(group(ArgGroup::new("mode").required(true).args(["noul", "choice"])))]
struct Args {
    /// Each input row is one noul question (positive,negative)
    #[arg(long)]
    noul: bool,
    /// Each input row is one choice question (label[=description],...)
    #[arg(long)]
    choice: bool,
    /// Input format
    #[arg(long, value_enum, default_value_t = Format::Json)]
    input: Format,
    /// Instructions for every question; a row's own instructions win
    #[arg(short, long)]
    instruction: Option<String>,
    /// Content sent as state; @FILE reads the file
    #[arg(short, long)]
    state: Option<String>,
    #[arg(short, long, env = "TYPESAFE_DEFAULT_MODEL", default_value = "jev-latest")]
    model: String,
    #[arg(long, env = "TYPESAFE_BASE_URL", default_value = "https://api.typesafe.ai")]
    base_url: String,
    /// Request timeout in seconds
    #[arg(short, long, default_value_t = 10)]
    timeout: u64,
    /// Timing and token usage to stderr
    #[arg(short, long)]
    verbose: bool,
    /// Input files; none or - reads stdin
    files: Vec<PathBuf>,
}

fn read_source(path: Option<&PathBuf>) -> Result<String, String> {
    match path {
        Some(p) if p.as_os_str() != "-" => {
            std::fs::read_to_string(p).map_err(|e| format!("{}: {e}", p.display()))
        }
        _ => {
            let mut text = String::new();
            std::io::stdin().read_to_string(&mut text).map_err(|e| format!("stdin: {e}"))?;
            Ok(text)
        }
    }
}

fn run(args: Args) -> Result<(), String> {
    let total = Instant::now();
    let api_key = std::env::var("TYPESAFE_API_KEY").map_err(|_| "TYPESAFE_API_KEY is not set")?;
    let mode = if args.noul { Mode::Noul } else { Mode::Choice };

    let read = Instant::now();
    let sources: Vec<Option<&PathBuf>> = match args.files.is_empty() {
        true => vec![None],
        false => args.files.iter().map(Some).collect(),
    };
    let mut specs = Vec::new();
    for source in sources {
        specs.extend(qnoul::parse_input(mode, args.input, &read_source(source)?)?);
    }
    let cli_state = match args.state.as_deref() {
        Some(s) if s.starts_with('@') => Some(read_source(Some(&PathBuf::from(&s[1..])))?),
        other => other.map(str::to_string),
    };
    let requests = specs
        .into_iter()
        .enumerate()
        .map(|(s, spec)| {
            let instruction = args.instruction.clone().or(spec.instruction);
            let state = qnoul::resolve_state(cli_state.clone().or(spec.state), instruction.as_deref())
                .map_err(|e| format!("spec {s}: {e}"))?;
            let body = qnoul::build_request(&spec.rows, instruction.as_deref(), state.clone(), &args.model)
                .map_err(|e| format!("spec {s}: {e}"))?;
            Ok((spec.rows, state, body))
        })
        .collect::<Result<Vec<_>, String>>()?;
    let read_time = read.elapsed();

    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(args.timeout)))
        .http_status_as_error(false)
        .build()
        .into();
    let url = format!("{}{}", args.base_url.trim_end_matches('/'), qnoul::SYSTEM_ONE_PATH);
    let results: Vec<Result<(Vec<Value>, Duration, Value), String>> = std::thread::scope(|scope| {
        let handles: Vec<_> = requests
            .iter()
            .enumerate()
            .map(|(s, (rows, state, body))| {
                let (agent, url, api_key) = (&agent, &url, &api_key);
                scope.spawn(move || {
                    let request = Instant::now();
                    let reply = send(agent, url, api_key, body).map_err(|e| format!("spec {s}: {e}"))?;
                    let out = qnoul::parse_response(rows, state, &reply).map_err(|e| format!("spec {s}: {e}"))?;
                    Ok((out, request.elapsed(), reply.get("usage").cloned().unwrap_or(Value::Null)))
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().unwrap_or_else(|_| Err("request thread panicked".to_string())))
            .collect()
    });

    let mut out = Vec::new();
    for (s, result) in results.into_iter().enumerate() {
        let (rows, request_time, usage) = result?;
        if args.verbose {
            eprintln!("spec={s} rows={} request={request_time:?} usage={usage}", rows.len());
        }
        out.extend(rows);
    }
    println!("{}", serde_json::to_string_pretty(&out).map_err(|e| e.to_string())?);
    if args.verbose {
        eprintln!("specs={} read={read_time:?} total={:?}", requests.len(), total.elapsed());
    }
    Ok(())
}

fn send(agent: &ureq::Agent, url: &str, api_key: &str, body: &Value) -> Result<Value, String> {
    let mut response = agent
        .post(url)
        .header("Authorization", format!("Bearer {api_key}"))
        .send_json(body)
        .map_err(|e| format!("request failed: {e}"))?;
    let status = response.status();
    let text = response
        .body_mut()
        .read_to_string()
        .map_err(|e| format!("reading response: {e}"))?;
    if !status.is_success() {
        return Err(format!("HTTP {status}: {text}"));
    }
    serde_json::from_str(&text).map_err(|e| format!("invalid response JSON: {e}"))
}

fn main() -> ExitCode {
    match run(Args::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("qnoul: {e}");
            ExitCode::FAILURE
        }
    }
}
