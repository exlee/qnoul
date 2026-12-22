# qnoul

Ask [TypeSafe AI](https://typesafe.ai) noul and choice questions from the terminal or from Rust.

- **noul**: the probability that a statement is true
- **choice**: one label out of several, with probabilities

## CLI

```sh
cargo install qnoul-cli
export TYPESAFE_API_KEY=...

echo '[{"positive": "is spam"}]' | qnoul --noul -s "Buy cheap watches now"
echo 'spam=unwanted ads,ham' | qnoul --choice --input csv -s @mail.txt
```

`qnoul` prints a JSON list with one object per question. For all options, run `qnoul --help`.

A JSON input can also hold the state and the instruction:

```json
{
  "state": "Buy cheap watches now",
  "instruction": "Classify the message",
  "questions": [{"criteria": {"spam": "unwanted ads", "ham": null}}]
}
```

## Library

```sh
cargo add qnoul-lib
```

```rust
use qnoul_lib::{Client, NoulRow, Spec};

let client = Client::builder(std::env::var("TYPESAFE_API_KEY")?).build();
let spec = Spec::new([NoulRow { positive: Some("is spam".into()), ..NoulRow::default() }])
    .with_state("Buy cheap watches now");
let reply = client.ask(&spec)?;
```

## License

[MIT](LICENSE)
