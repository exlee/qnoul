//! Client against a local fake systemone server, through the public API only.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use qnoul_lib::{Client, Error, NoulRow, RETRY_POLICY, RetryPolicy, Spec, question_name};
use serde_json::{Value, json};

const NO_WAIT: RetryPolicy = RetryPolicy { initial: Duration::ZERO, ..RETRY_POLICY };

/// Serve `replies` (status, body), one per connection; return the base URL and the request bodies.
fn serve(replies: Vec<(u16, String)>) -> (String, Arc<Mutex<Vec<Value>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    std::thread::spawn(move || {
        for (status, body) in replies {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream);
            let mut length = 0;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if let Some((name, value)) = line.split_once(':')
                    && name.eq_ignore_ascii_case("content-length")
                {
                    length = value.trim().parse().unwrap();
                }
                if line == "\r\n" {
                    break;
                }
            }
            let mut request = vec![0; length];
            reader.read_exact(&mut request).unwrap();
            log.lock().unwrap().push(serde_json::from_slice(&request).unwrap());
            let mut stream = reader.into_inner();
            write!(
                stream,
                "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });
    (url, seen)
}

fn spec(n: usize) -> Spec {
    let rows = (0..n).map(|i| NoulRow { positive: Some(format!("p{i}")), ..NoulRow::default() });
    Spec::new(rows).with_instruction("judge")
}

fn answers(n: usize) -> String {
    let answers: serde_json::Map<String, Value> =
        (0..n).map(|i| (question_name(i), json!({"noul": i as f64 / n as f64}))).collect();
    json!({"answers": answers, "usage": {"tokens": n}}).to_string()
}

#[test]
fn retryable_status_then_success_is_retried() {
    for status in [408, 429, 500, 503] {
        let (url, seen) = serve(vec![(status, String::new()), (200, answers(3))]);
        let retries = Arc::new(AtomicU32::new(0));
        let counter = retries.clone();
        let client = Client::builder("key")
            .base_url(url)
            .model("m")
            .retry_policy(NO_WAIT)
            .on_retry(move |_| {
                counter.fetch_add(1, Ordering::SeqCst);
            })
            .build();
        let reply = client.ask(&spec(3)).unwrap();
        assert_eq!(reply.results.len(), 3);
        assert_eq!(reply.retries, 1);
        assert_eq!(retries.load(Ordering::SeqCst), 1);
        assert!(seen.lock().unwrap().iter().all(|body| body["model"] == "m"));
    }
}

#[test]
fn client_error_is_not_retried() {
    let (url, seen) = serve(vec![(400, "bad".into()), (200, answers(1))]);
    let client = Client::builder("key").base_url(url).retry_policy(NO_WAIT).build();
    let err = client.ask(&spec(1)).unwrap_err();
    assert!(matches!(err, Error::Http { status: 400, .. }), "{err:?}");
    assert_eq!(seen.lock().unwrap().len(), 1);
}

#[test]
fn retries_stop_at_policy_limit() {
    let policy = RetryPolicy { max_retries: 2, ..NO_WAIT };
    let (url, _) = serve((0..=policy.max_retries).map(|_| (503, String::new())).collect());
    let client = Client::builder("key").base_url(url).retry_policy(policy).build();
    let err = client.ask(&spec(1)).unwrap_err();
    assert!(matches!(err, Error::GaveUp { retries, .. } if retries == policy.max_retries), "{err:?}");
}

#[test]
fn invalid_spec_fails_before_any_request() {
    let client = Client::builder("key").base_url("http://127.0.0.1:9").build();
    let err = client.ask(&Spec::new(Vec::<NoulRow>::new())).unwrap_err();
    assert!(matches!(err, Error::Input(_)), "{err:?}");
}
