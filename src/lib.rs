//! Pure core of qnoul: parse question rows, build the TypeSafe request, pair answers with rows.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

pub type Result<T> = std::result::Result<T, String>;

pub const SYSTEM_ONE_PATH: &str = "/v1/systemone";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Noul,
    Choice,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum Format {
    Csv,
    Json,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NoulRow {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub positive: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub negative: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChoiceRow {
    /// Label to description, in order. Values are strings or null.
    pub criteria: Map<String, Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Row {
    Noul(NoulRow),
    Choice(ChoiceRow),
}

fn non_empty(s: &str) -> Option<String> {
    (!s.is_empty()).then(|| s.to_string())
}

/// One input source: question rows and the shared state and instruction it sets.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Input {
    pub state: Option<String>,
    pub instruction: Option<String>,
    pub rows: Vec<Row>,
}

/// JSON object form: `{"state"?, "instruction"?, "questions": [rows]}`.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Document<T> {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instruction: Option<String>,
    pub questions: Vec<T>,
}

/// Parse one input source.
pub fn parse_input(mode: Mode, format: Format, text: &str) -> Result<Input> {
    match format {
        Format::Json => parse_json(mode, text),
        Format::Csv => parse_csv(mode, text).map(|rows| Input { rows, ..Input::default() }),
    }
}

/// Join sources in order; two sources that set different state or instruction are an error.
pub fn merge_inputs(inputs: Vec<Input>) -> Result<Input> {
    fn pick(name: &str, a: Option<String>, b: Option<String>) -> Result<Option<String>> {
        match (a, b) {
            (Some(a), Some(b)) if a != b => Err(format!("input sources set different {name} values")),
            (a, b) => Ok(a.or(b)),
        }
    }
    inputs.into_iter().try_fold(Input::default(), |acc, next| {
        Ok(Input {
            state: pick("state", acc.state, next.state)?,
            instruction: pick("instruction", acc.instruction, next.instruction)?,
            rows: acc.rows.into_iter().chain(next.rows).collect(),
        })
    })
}

fn parse_json(mode: Mode, text: &str) -> Result<Input> {
    let value: Value = serde_json::from_str(text).map_err(|e| format!("invalid JSON input: {e}"))?;
    let input = match mode {
        Mode::Noul => json_input(value, Row::Noul)?,
        Mode::Choice => json_input(value, Row::Choice)?,
    };
    for (i, row) in input.rows.iter().enumerate() {
        if let Row::Choice(r) = row
            && !r.criteria.values().all(|v| v.is_string() || v.is_null())
        {
            return Err(format!("row {i}: criteria values must be strings or null"));
        }
    }
    Ok(input)
}

fn json_input<T: serde::de::DeserializeOwned>(value: Value, wrap: fn(T) -> Row) -> Result<Input> {
    let err = |e: serde_json::Error| format!("invalid JSON input: {e}");
    let doc: Document<T> = match value {
        Value::Array(_) => Document {
            state: None,
            instruction: None,
            questions: serde_json::from_value(value).map_err(err)?,
        },
        _ => serde_json::from_value(value).map_err(err)?,
    };
    Ok(Input {
        state: doc.state,
        instruction: doc.instruction,
        rows: doc.questions.into_iter().map(wrap).collect(),
    })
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
            let record = record.map_err(|e| format!("invalid CSV input: {e}"))?;
            match mode {
                Mode::Noul => match record.len() {
                    2 => Ok(Row::Noul(NoulRow {
                        positive: non_empty(&record[0]),
                        negative: non_empty(&record[1]),
                        instructions: None,
                    })),
                    n => Err(format!("row {i}: noul needs 2 fields (positive,negative), got {n}")),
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

/// The `state` content: `--state` text, else the instruction text.
pub fn resolve_state(state: Option<String>, instruction: Option<&str>) -> Result<Value> {
    state
        .or_else(|| instruction.map(str::to_string))
        .map(Value::String)
        .ok_or_else(|| "--state or --instruction is required".to_string())
}

pub fn question_name(i: usize) -> String {
    format!("q{i}")
}

/// Build the systemone request body; each row becomes question `q<i>`.
pub fn build_request(rows: &[Row], instruction: Option<&str>, state: Value, model: &str) -> Result<Value> {
    if rows.is_empty() {
        return Err("no input rows".to_string());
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
                return Err(format!("row {i}: noul needs instructions, positive or negative"));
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
                return Err(format!("row {i}: choice needs at least one label"));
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

/// Pair each row with its answer: the row's fields plus the answer fields.
pub fn parse_response(rows: &[Row], body: &Value) -> Result<Value> {
    let answers = body
        .get("answers")
        .and_then(Value::as_object)
        .ok_or("response has no answers")?;
    rows.iter()
        .enumerate()
        .map(|(i, row)| {
            let name = question_name(i);
            let answer = answers
                .get(&name)
                .and_then(Value::as_object)
                .ok_or_else(|| format!("response has no answer {name}"))?;
            let (mut out, keys): (Map<String, Value>, &[&str]) = match row {
                Row::Noul(r) => (to_object(r), &["noul"]),
                Row::Choice(r) => (to_object(r), &["choice", "confidence", "probabilities"]),
            };
            for key in keys {
                let value = answer
                    .get(*key)
                    .ok_or_else(|| format!("answer {name} has no {key}"))?;
                out.insert((*key).to_string(), value.clone());
            }
            Ok(Value::Object(out))
        })
        .collect::<Result<Vec<Value>>>()
        .map(Value::Array)
}

fn to_object<T: Serialize>(row: &T) -> Map<String, Value> {
    match serde_json::to_value(row) {
        Ok(Value::Object(map)) => map,
        _ => Map::new(),
    }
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
            prop_assert_eq!(parse_input(Mode::Noul, Format::Csv, &csv_text(&records)).map_err(TestCaseError::fail)?.rows, expected.clone());
            prop_assert_eq!(parse_input(Mode::Noul, Format::Json, &serde_json::to_string(&rows).unwrap()).map_err(TestCaseError::fail)?.rows, expected);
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
            prop_assert_eq!(parse_input(Mode::Choice, Format::Csv, &csv_text(&records)).map_err(TestCaseError::fail)?.rows, expected.clone());
            prop_assert_eq!(parse_input(Mode::Choice, Format::Json, &serde_json::to_string(&rows).unwrap()).map_err(TestCaseError::fail)?.rows, expected);
        }

        #[test]
        fn json_object_form_carries_state_and_instruction(
            rows in noul_rows(),
            state in prop::option::of(TEXT),
            instruction in prop::option::of(TEXT),
        ) {
            let doc = Document { state: state.clone(), instruction: instruction.clone(), questions: rows.clone() };
            let input = parse_input(Mode::Noul, Format::Json, &serde_json::to_string(&doc).unwrap())
                .map_err(TestCaseError::fail)?;
            prop_assert_eq!(input.state, state);
            prop_assert_eq!(input.instruction, instruction);
            prop_assert_eq!(input.rows, rows.into_iter().map(Row::Noul).collect::<Vec<_>>());
        }

        #[test]
        fn merge_keeps_rows_and_rejects_conflicts(a in TEXT, b in TEXT, rows in noul_rows()) {
            let typed: Vec<Row> = rows.into_iter().map(Row::Noul).collect();
            let first = Input { state: Some(a.clone()), instruction: None, rows: typed.clone() };
            let second = Input { state: Some(b.clone()), instruction: Some(b.clone()), rows: typed.clone() };
            let merged = merge_inputs(vec![first, second]);
            if a == b {
                let merged = merged.map_err(TestCaseError::fail)?;
                prop_assert_eq!(merged.rows, typed.iter().chain(&typed).cloned().collect::<Vec<_>>());
                prop_assert_eq!(merged.instruction, Some(b));
            } else {
                prop_assert!(merged.is_err());
            }
        }

        #[test]
        fn request_keeps_noul_rows_in_order(rows in noul_rows(), model in TEXT) {
            let typed: Vec<Row> = rows.iter().cloned().map(Row::Noul).collect();
            let body = build_request(&typed, None, Value::Null, &model).map_err(TestCaseError::fail)?;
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
            let body = build_request(&typed, Some(&instruction), Value::Null, "m").map_err(TestCaseError::fail)?;
            for (i, row) in rows.iter().enumerate() {
                let q = &body["questions"][question_name(i)];
                prop_assert_eq!(q["criteria"].as_object().unwrap(), &row.criteria);
                prop_assert_eq!(q["instructions"].as_str(), Some(instruction.as_str()));
            }
        }

        #[test]
        fn response_pairs_rows_with_answers(rows in noul_rows(), seed in 0.0f64..1.0) {
            let typed: Vec<Row> = rows.iter().cloned().map(Row::Noul).collect();
            let probability = |i: usize| (seed + i as f64) / rows.len() as f64;
            let answers: Map<String, Value> = (0..rows.len()).rev()
                .map(|i| (question_name(i), json!({"type": "noul", "noul": probability(i)})))
                .collect();
            let out = parse_response(&typed, &json!({"answers": answers})).map_err(TestCaseError::fail)?;
            let out = out.as_array().unwrap();
            prop_assert_eq!(out.len(), rows.len());
            for (i, row) in rows.iter().enumerate() {
                prop_assert_eq!(out[i]["positive"].as_str(), row.positive.as_deref());
                prop_assert_eq!(out[i]["noul"].as_f64(), Some(probability(i)));
            }
        }
    }

    #[test]
    fn missing_answer_is_an_error() {
        let rows = vec![Row::Noul(NoulRow { positive: Some("a".into()), negative: None, instructions: None })];
        assert!(parse_response(&rows, &json!({"answers": {}})).is_err());
    }

    #[test]
    fn noul_without_any_description_is_an_error() {
        let rows = vec![Row::Noul(NoulRow { positive: None, negative: None, instructions: None })];
        assert!(build_request(&rows, None, Value::Null, "m").is_err());
    }
}
