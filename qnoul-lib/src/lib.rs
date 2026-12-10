//! Ask TypeSafe AI noul and choice questions.
//!
//! Parse question rows ([`parse_input`]) or build a [`Spec`] in code, then ask with a [`Client`]:
//!
//! ```no_run
//! use qnoul_lib::{Client, NoulRow, Spec};
//!
//! let client = Client::builder(std::env::var("TYPESAFE_API_KEY")?).build();
//! let spec = Spec::new([NoulRow { positive: Some("is spam".into()), ..NoulRow::default() }])
//!     .with_state("Buy cheap watches now");
//! let reply = client.ask(&spec)?;
//! println!("{}", serde_json::to_string_pretty(&reply.results)?);
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! The pure parts (parsing, [`build_request`], [`parse_response`], [`retry_delay`]) do no I/O.
//! Feature `clap` derives `clap::ValueEnum` for [`Format`].

#![warn(missing_docs)]

mod client;
mod error;

pub use client::{Client, ClientBuilder, DEFAULT_BASE_URL, DEFAULT_MODEL, DEFAULT_TIMEOUT, Reply, RetryEvent};
pub use error::{Error, Result};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

/// Path of the systemone endpoint under the base URL.
pub const SYSTEM_ONE_PATH: &str = "/v1/systemone";

/// Question kind of every row in one input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Yes or no probability, with optional positive and negative descriptions.
    Noul,
    /// One label out of several.
    Choice,
}

/// Input text format.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "clap", derive(clap::ValueEnum))]
pub enum Format {
    /// One row per record: `positive,negative` or `label[=description],...`.
    Csv,
    /// A spec object, a list of spec objects or a list of rows.
    Json,
}

/// Noul question row.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NoulRow {
    /// Description of the true case.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub positive: Option<String>,
    /// Description of the false case.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub negative: Option<String>,
    /// Instructions for this row; win over the spec instruction.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
}

/// Choice question row.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChoiceRow {
    /// Label to description, in order. Values are strings or null.
    pub criteria: Map<String, Value>,
    /// Instructions for this row; win over the spec instruction.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
}

/// One question.
#[derive(Clone, Debug, PartialEq)]
pub enum Row {
    /// Noul question.
    Noul(NoulRow),
    /// Choice question.
    Choice(ChoiceRow),
}

impl From<NoulRow> for Row {
    fn from(row: NoulRow) -> Self {
        Row::Noul(row)
    }
}

impl From<ChoiceRow> for Row {
    fn from(row: ChoiceRow) -> Self {
        Row::Choice(row)
    }
}

fn non_empty(s: &str) -> Option<String> {
    (!s.is_empty()).then(|| s.to_string())
}

/// One request: question rows with their shared state and instruction.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Spec {
    /// Content the questions are about; falls back to the instruction.
    pub state: Option<String>,
    /// Instructions for rows without their own.
    pub instruction: Option<String>,
    /// Questions, asked as `q0`, `q1`, ...
    pub rows: Vec<Row>,
}

/// Request body of one spec, with the state it carries.
#[derive(Clone, Debug, PartialEq)]
pub struct Request {
    /// State sent in the body.
    pub state: Value,
    /// Complete systemone request body.
    pub body: Value,
}

impl Spec {
    /// Spec with the given rows and no state or instruction.
    pub fn new<R: Into<Row>>(rows: impl IntoIterator<Item = R>) -> Self {
        Spec { rows: rows.into_iter().map(Into::into).collect(), ..Spec::default() }
    }

    /// Set the state.
    pub fn with_state(mut self, state: impl Into<String>) -> Self {
        self.state = Some(state.into());
        self
    }

    /// Set the instruction.
    pub fn with_instruction(mut self, instruction: impl Into<String>) -> Self {
        self.instruction = Some(instruction.into());
        self
    }

    /// Build the systemone request for `model`.
    pub fn request(&self, model: &str) -> Result<Request> {
        let state = resolve_state(self.state.clone(), self.instruction.as_deref())?;
        let body = build_request(&self.rows, self.instruction.as_deref(), state.clone(), model)?;
        Ok(Request { state, body })
    }
}

/// JSON spec: `{"state"?, "instruction"?, "questions": [rows]}`.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Document<T> {
    /// Spec state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    /// Spec instruction.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instruction: Option<String>,
    /// Question rows.
    pub questions: Vec<T>,
}

/// Parse one input source into specs. JSON takes `SPEC`, `[SPEC]` or `[rows]`; CSV is one spec.
pub fn parse_input(mode: Mode, format: Format, text: &str) -> Result<Vec<Spec>> {
    let specs = match format {
        Format::Json => parse_json(mode, text)?,
        Format::Csv => vec![Spec { rows: parse_csv(mode, text)?, ..Spec::default() }],
    };
    for (s, spec) in specs.iter().enumerate() {
        for (i, row) in spec.rows.iter().enumerate() {
            if let Row::Choice(r) = row
                && !r.criteria.values().all(|v| v.is_string() || v.is_null())
            {
                return Err(Error::Input(format!("spec {s} row {i}: criteria values must be strings or null")));
            }
        }
    }
    Ok(specs)
}

fn parse_json(mode: Mode, text: &str) -> Result<Vec<Spec>> {
    let value: Value = serde_json::from_str(text).map_err(|e| Error::Input(format!("invalid JSON input: {e}")))?;
    match mode {
        Mode::Noul => json_specs(value, Row::Noul),
        Mode::Choice => json_specs(value, Row::Choice),
    }
}

fn is_spec(value: &Value) -> bool {
    value.as_object().is_some_and(|o| o.contains_key("questions"))
}

fn json_specs<T: serde::de::DeserializeOwned>(value: Value, wrap: fn(T) -> Row) -> Result<Vec<Spec>> {
    let err = |e: serde_json::Error| Error::Input(format!("invalid JSON input: {e}"));
    let docs: Vec<Document<T>> = match &value {
        Value::Array(items) if items.first().is_some_and(is_spec) => {
            serde_json::from_value(value).map_err(err)?
        }
        Value::Array(_) => vec![Document {
            state: None,
            instruction: None,
            questions: serde_json::from_value(value).map_err(err)?,
        }],
        _ => vec![serde_json::from_value(value).map_err(err)?],
    };
    Ok(docs
        .into_iter()
        .map(|doc| Spec {
            state: doc.state,
            instruction: doc.instruction,
            rows: doc.questions.into_iter().map(wrap).collect(),
        })
        .collect())
}

fn parse_csv(mode: Mode, text: &str) -> Result<Vec<Row>> {
    let mut reader = csv::ReaderBuilder::new()
        .has_headers(false)
        .flexible(true)
        .trim(csv::Trim::All)
        .from_reader(text.as_bytes());
    reader
        .records()
        .enumerate()
        .map(|(i, record)| {
            let record = record.map_err(|e| Error::Input(format!("invalid CSV input: {e}")))?;
            match mode {
                Mode::Noul => match record.len() {
                    2 => Ok(Row::Noul(NoulRow {
                        positive: non_empty(&record[0]),
                        negative: non_empty(&record[1]),
                        instructions: None,
                    })),
                    n => Err(Error::Input(format!("row {i}: noul needs 2 fields (positive,negative), got {n}"))),
                },
                Mode::Choice => Ok(Row::Choice(ChoiceRow {
                    criteria: record
                        .iter()
                        .map(|cell| match cell.split_once('=') {
                            Some((label, desc)) => {
                                (label.trim().to_string(), Value::String(desc.trim().to_string()))
                            }
                            None => (cell.to_string(), Value::Null),
                        })
                        .collect(),
                    instructions: None,
                })),
            }
        })
        .collect()
}

/// The `state` content: the state text, else the instruction text.
pub fn resolve_state(state: Option<String>, instruction: Option<&str>) -> Result<Value> {
    state
        .or_else(|| instruction.map(str::to_string))
        .map(Value::String)
        .ok_or_else(|| Error::Input("state or instruction is required".into()))
}

/// Request name of question `i`.
pub fn question_name(i: usize) -> String {
    format!("q{i}")
}

/// Build the systemone request body; each row becomes question `q<i>`.
pub fn build_request(rows: &[Row], instruction: Option<&str>, state: Value, model: &str) -> Result<Value> {
    if rows.is_empty() {
        return Err(Error::Input("no input rows".into()));
    }
    let questions = rows
        .iter()
        .enumerate()
        .map(|(i, row)| question(i, row, instruction).map(|q| (question_name(i), q)))
        .collect::<Result<Map<String, Value>>>()?;
    Ok(json!({"state": state, "model": model, "questions": questions}))
}

fn question(i: usize, row: &Row, instruction: Option<&str>) -> Result<Value> {
    let mut q = Map::new();
    let row_instructions = match row {
        Row::Noul(r) => r.instructions.as_deref(),
        Row::Choice(r) => r.instructions.as_deref(),
    };
    let instructions = row_instructions.or(instruction);
    match row {
        Row::Noul(r) => {
            q.insert("type".into(), "noul".into());
            let mut criteria = Map::new();
            if let Some(p) = &r.positive {
                criteria.insert("true".into(), p.clone().into());
            }
            if let Some(n) = &r.negative {
                criteria.insert("false".into(), n.clone().into());
            }
            if instructions.is_none() && criteria.is_empty() {
                return Err(Error::Input(format!("row {i}: noul needs instructions, positive or negative")));
            }
            if let Some(text) = instructions {
                q.insert("instructions".into(), text.into());
            }
            if !criteria.is_empty() {
                q.insert("criteria".into(), criteria.into());
            }
        }
        Row::Choice(r) => {
            if r.criteria.is_empty() {
                return Err(Error::Input(format!("row {i}: choice needs at least one label")));
            }
            q.insert("type".into(), "choice".into());
            if let Some(text) = instructions {
                q.insert("instructions".into(), text.into());
            }
            q.insert("criteria".into(), r.criteria.clone().into());
        }
    }
    Ok(q.into())
}

/// Pair each row with its answer: the request state, the row's fields and the answer fields.
pub fn parse_response(rows: &[Row], state: &Value, body: &Value) -> Result<Vec<Value>> {
    let answers = body
        .get("answers")
        .and_then(Value::as_object)
        .ok_or_else(|| Error::Response("response has no answers".into()))?;
    rows.iter()
        .enumerate()
        .map(|(i, row)| {
            let name = question_name(i);
            let answer = answers
                .get(&name)
                .and_then(Value::as_object)
                .ok_or_else(|| Error::Response(format!("response has no answer {name}")))?;
            let (fields, keys): (Map<String, Value>, &[&str]) = match row {
                Row::Noul(r) => (to_object(r), &["noul"]),
                Row::Choice(r) => (to_object(r), &["choice", "confidence", "probabilities"]),
            };
            let mut out = Map::new();
            out.insert("state".into(), state.clone());
            out.extend(fields);
            for key in keys {
                let value = answer
                    .get(*key)
                    .ok_or_else(|| Error::Response(format!("answer {name} has no {key}")))?;
                out.insert((*key).to_string(), value.clone());
            }
            Ok(Value::Object(out))
        })
        .collect()
}

fn to_object<T: Serialize>(row: &T) -> Map<String, Value> {
    match serde_json::to_value(row) {
        Ok(Value::Object(map)) => map,
        _ => Map::new(),
    }
}

/// Exponential backoff with jitter; server `retry-after-ms` / `retry-after` headers win.
#[derive(Clone, Copy, Debug)]
pub struct RetryPolicy {
    /// Retries after the first attempt.
    pub max_retries: u32,
    /// Delay before the first retry.
    pub initial: std::time::Duration,
    /// Upper bound of every computed delay.
    pub max: std::time::Duration,
    /// Fraction of each delay randomly subtracted, 0 to 1.
    pub jitter: f64,
}

/// Default retry policy.
pub const RETRY_POLICY: RetryPolicy = RetryPolicy {
    max_retries: 8,
    initial: std::time::Duration::from_millis(500),
    max: std::time::Duration::from_secs(30),
    jitter: 0.25,
};

/// 408, 429 and 5xx are worth retrying.
pub fn is_retryable_status(status: u16) -> bool {
    matches!(status, 408 | 429 | 500..=599)
}

/// Server delay from `retry-after-ms`, else `retry-after` in seconds.
pub fn parse_retry_after(retry_after_ms: Option<&str>, retry_after: Option<&str>) -> Option<std::time::Duration> {
    let number = |s: &str| s.trim().parse::<f64>().ok().filter(|n| n.is_finite() && *n >= 0.0);
    retry_after_ms
        .and_then(number)
        .map(|ms| std::time::Duration::from_secs_f64(ms / 1000.0))
        .or_else(|| retry_after.and_then(number).map(std::time::Duration::from_secs_f64))
}

/// Wait before retry number `attempt` (0-based); `random` is uniform in [0, 1).
pub fn retry_delay(
    policy: &RetryPolicy,
    attempt: u32,
    random: f64,
    server: Option<std::time::Duration>,
) -> std::time::Duration {
    server.unwrap_or_else(|| {
        let exponential = policy.initial.saturating_mul(2u32.saturating_pow(attempt)).min(policy.max);
        exponential.mul_f64(1.0 - random.clamp(0.0, 1.0) * policy.jitter)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    const TEXT: &str = "[a-zA-Z,\"=]([a-zA-Z ,\"=]{0,8}[a-zA-Z,\"=])?";
    const LABEL: &str = "[a-zA-Z,\"]([a-zA-Z ,\"]{0,6}[a-zA-Z,\"])?";

    fn csv_text(records: &[Vec<String>]) -> String {
        let mut writer = csv::WriterBuilder::new().flexible(true).from_writer(vec![]);
        records.iter().for_each(|r| writer.write_record(r).unwrap());
        String::from_utf8(writer.into_inner().unwrap()).unwrap()
    }

    fn noul_rows() -> impl Strategy<Value = Vec<NoulRow>> {
        prop::collection::vec((TEXT, TEXT), 1..5).prop_map(|pairs| {
            pairs
                .into_iter()
                .map(|(p, n)| NoulRow { positive: Some(p), negative: Some(n), instructions: None })
                .collect()
        })
    }

    fn choice_rows() -> impl Strategy<Value = Vec<ChoiceRow>> {
        let criteria = prop::collection::vec((LABEL, prop::option::of(TEXT)), 1..4).prop_map(|items| {
            let mut map = Map::new();
            for (label, desc) in items {
                map.entry(label).or_insert(desc.map_or(Value::Null, Value::String));
            }
            map
        });
        prop::collection::vec(criteria, 1..4)
            .prop_map(|all| all.into_iter().map(|criteria| ChoiceRow { criteria, instructions: None }).collect())
    }

    proptest! {
        #[test]
        fn noul_csv_and_json_agree(rows in noul_rows()) {
            let records: Vec<Vec<String>> = rows.iter()
                .map(|r| vec![r.positive.clone().unwrap(), r.negative.clone().unwrap()])
                .collect();
            let expected: Vec<Row> = rows.iter().cloned().map(Row::Noul).collect();
            prop_assert_eq!(one(parse_input(Mode::Noul, Format::Csv, &csv_text(&records)))?.rows, expected.clone());
            prop_assert_eq!(one(parse_input(Mode::Noul, Format::Json, &serde_json::to_string(&rows).unwrap()))?.rows, expected);
        }

        #[test]
        fn choice_csv_and_json_agree(rows in choice_rows()) {
            let records: Vec<Vec<String>> = rows.iter()
                .map(|r| r.criteria.iter().map(|(label, desc)| match desc.as_str() {
                    Some(d) => format!("{label}={d}"),
                    None => label.clone(),
                }).collect())
                .collect();
            let expected: Vec<Row> = rows.iter().cloned().map(Row::Choice).collect();
            prop_assert_eq!(one(parse_input(Mode::Choice, Format::Csv, &csv_text(&records)))?.rows, expected.clone());
            prop_assert_eq!(one(parse_input(Mode::Choice, Format::Json, &serde_json::to_string(&rows).unwrap()))?.rows, expected);
        }

        #[test]
        fn json_object_form_carries_state_and_instruction(
            rows in noul_rows(),
            state in prop::option::of(TEXT),
            instruction in prop::option::of(TEXT),
        ) {
            let doc = Document { state: state.clone(), instruction: instruction.clone(), questions: rows.clone() };
            let input = one(parse_input(Mode::Noul, Format::Json, &serde_json::to_string(&doc).unwrap()))?;
            prop_assert_eq!(input.state, state);
            prop_assert_eq!(input.instruction, instruction);
            prop_assert_eq!(input.rows, rows.into_iter().map(Row::Noul).collect::<Vec<_>>());
        }

        #[test]
        fn json_spec_list_keeps_each_spec(
            specs in prop::collection::vec((prop::option::of(TEXT), prop::option::of(TEXT), choice_rows()), 1..4),
        ) {
            let docs: Vec<Document<ChoiceRow>> = specs.iter()
                .map(|(state, instruction, rows)| Document { state: state.clone(), instruction: instruction.clone(), questions: rows.clone() })
                .collect();
            let parsed = parse_input(Mode::Choice, Format::Json, &serde_json::to_string(&docs).unwrap())
                .map_err(fail)?;
            let expected: Vec<Spec> = specs.into_iter()
                .map(|(state, instruction, rows)| Spec { state, instruction, rows: rows.into_iter().map(Row::Choice).collect() })
                .collect();
            prop_assert_eq!(parsed, expected);
        }

        #[test]
        fn request_keeps_noul_rows_in_order(rows in noul_rows(), model in TEXT) {
            let typed: Vec<Row> = rows.iter().cloned().map(Row::Noul).collect();
            let body = build_request(&typed, None, Value::Null, &model).map_err(fail)?;
            let questions = body["questions"].as_object().unwrap();
            prop_assert_eq!(questions.keys().cloned().collect::<Vec<_>>(),
                (0..rows.len()).map(question_name).collect::<Vec<_>>());
            for (i, row) in rows.iter().enumerate() {
                let criteria = &questions[&question_name(i)]["criteria"];
                prop_assert_eq!(criteria["true"].as_str(), row.positive.as_deref());
                prop_assert_eq!(criteria["false"].as_str(), row.negative.as_deref());
            }
            prop_assert_eq!(body["model"].as_str(), Some(model.as_str()));
        }

        #[test]
        fn request_keeps_choice_label_order(rows in choice_rows(), instruction in TEXT) {
            let typed: Vec<Row> = rows.iter().cloned().map(Row::Choice).collect();
            let body = build_request(&typed, Some(&instruction), Value::Null, "m").map_err(fail)?;
            for (i, row) in rows.iter().enumerate() {
                let q = &body["questions"][question_name(i)];
                prop_assert_eq!(q["criteria"].as_object().unwrap(), &row.criteria);
                prop_assert_eq!(q["instructions"].as_str(), Some(instruction.as_str()));
            }
        }

        #[test]
        fn response_pairs_rows_with_answers(rows in noul_rows(), seed in 0.0f64..1.0, state in TEXT) {
            let typed: Vec<Row> = rows.iter().cloned().map(Row::Noul).collect();
            let probability = |i: usize| (seed + i as f64) / rows.len() as f64;
            let answers: Map<String, Value> = (0..rows.len()).rev()
                .map(|i| (question_name(i), json!({"type": "noul", "noul": probability(i)})))
                .collect();
            let state = Value::String(state);
            let out = parse_response(&typed, &state, &json!({"answers": answers})).map_err(fail)?;
            prop_assert_eq!(out.len(), rows.len());
            for (i, row) in rows.iter().enumerate() {
                prop_assert_eq!(&out[i]["state"], &state);
                prop_assert_eq!(out[i]["positive"].as_str(), row.positive.as_deref());
                prop_assert_eq!(out[i]["noul"].as_f64(), Some(probability(i)));
            }
        }
    }

    #[test]
    fn missing_answer_is_an_error() {
        let rows = vec![Row::Noul(NoulRow { positive: Some("a".into()), negative: None, instructions: None })];
        assert!(parse_response(&rows, &Value::Null, &json!({"answers": {}})).is_err());
    }

    proptest! {
        #[test]
        fn backoff_grows_within_bounds(attempt in 0u32..40, random in 0.0f64..1.0) {
            let p = RETRY_POLICY;
            let delay = retry_delay(&p, attempt, random, None);
            prop_assert!(delay <= p.max);
            prop_assert!(delay >= retry_delay(&p, attempt, 1.0, None));
            prop_assert!(retry_delay(&p, attempt + 1, 0.0, None) >= retry_delay(&p, attempt, 0.0, None));
        }

        #[test]
        fn server_delay_wins(attempt in 0u32..40, random in 0.0f64..1.0, ms in 0u64..1_000_000) {
            let server = parse_retry_after(Some(&ms.to_string()), Some("1"));
            prop_assert_eq!(server, Some(std::time::Duration::from_millis(ms)));
            prop_assert_eq!(retry_delay(&RETRY_POLICY, attempt, random, server), server.unwrap());
        }

        #[test]
        fn retry_after_seconds_used_without_ms(secs in 0u64..100_000, junk in "[a-z]{0,5}") {
            prop_assert_eq!(parse_retry_after(Some(&junk), Some(&secs.to_string())),
                Some(std::time::Duration::from_secs(secs)));
        }

        #[test]
        fn success_is_never_retried(status in 200u16..300) {
            prop_assert!(!is_retryable_status(status));
        }
    }

    fn fail(e: Error) -> TestCaseError {
        TestCaseError::fail(e.to_string())
    }

    fn one(specs: Result<Vec<Spec>>) -> std::result::Result<Spec, TestCaseError> {
        let mut specs = specs.map_err(fail)?;
        prop_assert_eq!(specs.len(), 1);
        Ok(specs.remove(0))
    }

    #[test]
    fn noul_without_any_description_is_an_error() {
        let rows = vec![Row::Noul(NoulRow { positive: None, negative: None, instructions: None })];
        assert!(build_request(&rows, None, Value::Null, "m").is_err());
    }
}
