use std::io::Read;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use clap::{ArgGroup, Parser};
use qnoul_lib::{Client, DEFAULT_BASE_URL, DEFAULT_MODEL, DEFAULT_TIMEOUT, Format, Mode};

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
    #[arg(short, long, env = "TYPESAFE_DEFAULT_MODEL", default_value = DEFAULT_MODEL)]
    model: String,
    #[arg(long, env = "TYPESAFE_BASE_URL", default_value = DEFAULT_BASE_URL)]
    base_url: String,
    /// Request timeout in seconds
    #[arg(short, long, default_value_t = DEFAULT_TIMEOUT.as_secs())]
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
        specs.extend(qnoul_lib::parse_input(mode, args.input, &read_source(source)?).map_err(|e| e.to_string())?);
    }
    let cli_state = match args.state.as_deref() {
        Some(s) if s.starts_with('@') => Some(read_source(Some(&PathBuf::from(&s[1..])))?),
        other => other.map(str::to_string),
    };
    for (s, spec) in specs.iter_mut().enumerate() {
        spec.instruction = args.instruction.clone().or(spec.instruction.take());
        spec.state = cli_state.clone().or(spec.state.take());
        spec.request(&args.model).map_err(|e| format!("spec {s}: {e}"))?;
    }
    let read_time = read.elapsed();

    let mut builder = Client::builder(api_key)
        .base_url(&args.base_url)
        .model(&args.model)
        .timeout(Duration::from_secs(args.timeout));
    if args.verbose {
        builder = builder.on_retry(|e| {
            eprintln!("spec={} retry={} wait={:?} reason={}", e.spec, e.retry, e.wait, e.reason);
        });
    }
    let client = builder.build();

    let mut out = Vec::new();
    for (s, result) in client.ask_all(&specs).into_iter().enumerate() {
        let reply = result.map_err(|e| format!("spec {s}: {e}"))?;
        if args.verbose {
            eprintln!("spec={s} rows={} request={:?} usage={}", reply.results.len(), reply.elapsed, reply.usage);
        }
        out.extend(reply.results);
    }
    println!("{}", serde_json::to_string_pretty(&out).map_err(|e| e.to_string())?);
    if args.verbose {
        eprintln!("specs={} read={read_time:?} total={:?}", specs.len(), total.elapsed());
    }
    Ok(())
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
