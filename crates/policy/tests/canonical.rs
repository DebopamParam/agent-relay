//! Property-style tests for `canonical_body`: many generated bodies from a fixed seed, so the
//! run is the same every time and needs no extra crate. Each property is one the security
//! model leans on: the gateway forwards exactly the bytes it checked, and nothing ambiguous
//! (a duplicate key two parsers could read differently, a non-finite number, an absurd depth
//! or size) gets that far.

use policy::consts::MAX_BODY;
use policy::json::{JsonError, MAX_DEPTH, MAX_INT_DIGITS};
use policy::{canonical_body, Json};

/// xorshift64*: deterministic, good enough to spread cases.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }
}

const SCALARS: &[&str] = &[
    "0",
    "-1",
    "12345678901234567890123456789",
    "1.5",
    "-0.0",
    "1e-7",
    "2.5E+20",
    "true",
    "false",
    "null",
    "\"\"",
    "\"x\"",
    "\"caf\\u00e9\"",
    "\"\\ud83d\\ude00\"",
    "\"tab\\tquote\\\"\"",
    "\"\u{4e2d}\"",
];

/// Random whitespace, as a client may format its body.
fn ws(rng: &mut Rng) -> &'static str {
    rng.pick(&["", "", " ", "\n", "\t ", "\r\n  "])
}

/// A random JSON text with distinct keys in every object.
fn value(rng: &mut Rng, depth: usize) -> String {
    let kind = if depth >= 5 { 0 } else { rng.below(4) };
    match kind {
        0 | 1 => rng.pick(SCALARS).to_string(),
        2 => {
            let items: Vec<String> = (0..rng.below(4))
                .map(|_| format!("{}{}{}", ws(rng), value(rng, depth + 1), ws(rng)))
                .collect();
            format!("[{}]", items.join(","))
        }
        _ => object(rng, depth),
    }
}

fn object(rng: &mut Rng, depth: usize) -> String {
    let n = rng.below(4);
    let items: Vec<String> = (0..n)
        .map(|i| {
            format!(
                "{}\"k{i}\"{}:{}{}",
                ws(rng),
                ws(rng),
                ws(rng),
                value(rng, depth + 1)
            )
        })
        .collect();
    format!("{{{}}}", items.join(","))
}

fn cases(seed: u64, n: usize) -> impl Iterator<Item = (Rng, String)> {
    let mut rng = Rng(seed);
    (0..n).map(move |_| {
        let body = object(&mut rng, 0);
        (Rng(rng.next() | 1), body)
    })
}

/// Every `{` that opens an object, as byte offsets.
fn object_starts(body: &str) -> Vec<usize> {
    let mut starts = Vec::new();
    let mut in_string = false;
    let mut escaped = false;
    for (i, c) in body.char_indices() {
        match (in_string, escaped, c) {
            (true, true, _) => escaped = false,
            (true, false, '\\') => escaped = true,
            (true, false, '"') => in_string = false,
            (false, _, '"') => in_string = true,
            (false, _, '{') => starts.push(i),
            _ => {}
        }
    }
    starts
}

#[test]
fn generated_bodies_round_trip_to_a_fixed_point() {
    for (_, body) in cases(1, 3000) {
        let (parsed, once) =
            canonical_body(body.as_bytes()).unwrap_or_else(|e| panic!("{e}: {body}"));
        let (again, twice) = canonical_body(&once).expect("canonical output parses");
        assert_eq!(once, twice, "re-encoding is not stable for {body}");
        assert_eq!(Json::Object(parsed), Json::Object(again));
        assert!(once.is_ascii(), "output is ASCII (ensure_ascii)");
        assert!(
            !once.contains(&b'\n') && !once.contains(&b' '),
            "no whitespace in the output"
        );
    }
}

#[test]
fn whitespace_never_changes_the_forwarded_bytes() {
    for (mut rng, body) in cases(2, 1500) {
        let (_, want) = canonical_body(body.as_bytes()).unwrap();
        // Re-space: outside strings, add whitespace after every structural character.
        let mut spaced = String::new();
        let mut in_string = false;
        let mut escaped = false;
        for c in body.chars() {
            spaced.push(c);
            match (in_string, escaped, c) {
                (true, true, _) => escaped = false,
                (true, false, '\\') => escaped = true,
                (true, false, '"') => in_string = false,
                (false, _, '"') => in_string = true,
                (false, _, '{' | '[' | ',' | ':') => spaced.push_str(ws(&mut rng)),
                _ => {}
            }
        }
        let spaced = format!("{}{spaced}{}", ws(&mut rng), ws(&mut rng));
        let (_, got) =
            canonical_body(spaced.as_bytes()).unwrap_or_else(|e| panic!("{e}: {spaced}"));
        assert_eq!(want, got, "{spaced}");
    }
}

#[test]
fn a_duplicate_key_at_any_depth_is_refused() {
    let mut tried = 0;
    for (mut rng, body) in cases(3, 2000) {
        let starts = object_starts(&body);
        let at = starts[rng.below(starts.len())];
        // Give the chosen object two members named "dup" (one possibly spelled with an escape).
        let key = rng.pick(&["\"dup\"", "\"d\\u0075p\""]).to_string();
        let first = format!("\"dup\":{},", rng.pick(SCALARS));
        let second = format!("{key}:{},", rng.pick(SCALARS));
        let mutated = format!("{}{first}{second}{}", &body[..=at], &body[at + 1..]);
        let got = canonical_body(mutated.as_bytes());
        assert!(
            matches!(got, Err(JsonError::DuplicateKey(_))),
            "{mutated}: {got:?}"
        );
        tried += 1;
    }
    assert_eq!(tried, 2000);
}

#[test]
fn non_finite_numbers_anywhere_are_refused() {
    let bad = [
        "NaN",
        "Infinity",
        "-Infinity",
        "1e400",
        "-1e400",
        "1E309",
        "123456789e999",
    ];
    for (mut rng, body) in cases(4, 2000) {
        let starts = object_starts(&body);
        let at = starts[rng.below(starts.len())];
        let mutated = format!(
            "{}\"bad\":{},{}",
            &body[..=at],
            rng.pick(&bad),
            &body[at + 1..]
        );
        let got = canonical_body(mutated.as_bytes());
        assert!(got.is_err(), "{mutated} was accepted");
    }
    // Tiny numbers are not infinite: they underflow to zero, as in Python.
    let (_, out) = canonical_body(b"{\"a\":1e-400}").unwrap();
    assert_eq!(out, b"{\"a\":0.0}");
}

#[test]
fn nesting_is_capped_at_max_depth() {
    let nested = |levels: usize| {
        // One object plus (levels - 1) arrays.
        format!(
            "{{\"a\":{}{}}}",
            "[".repeat(levels - 1),
            "]".repeat(levels - 1)
        )
    };
    assert!(canonical_body(nested(MAX_DEPTH).as_bytes()).is_ok());
    assert_eq!(
        canonical_body(nested(MAX_DEPTH + 1).as_bytes()),
        Err(JsonError::TooDeep)
    );
    // Far deeper input fails the same way, without exhausting the stack.
    assert_eq!(
        canonical_body(nested(200_000).as_bytes()),
        Err(JsonError::TooDeep)
    );
    let objects = format!(
        "{}1{}",
        "{\"a\":".repeat(MAX_DEPTH + 1),
        "}".repeat(MAX_DEPTH + 1)
    );
    assert_eq!(canonical_body(objects.as_bytes()), Err(JsonError::TooDeep));
}

#[test]
fn integers_keep_every_digit_up_to_pythons_limit() {
    for digits in [1, 19, 20, 39, 400, MAX_INT_DIGITS] {
        for sign in ["", "-"] {
            let number = format!("{sign}{}", "7".repeat(digits));
            let body = format!("{{\"n\":{number}}}");
            let (_, out) = canonical_body(body.as_bytes()).unwrap();
            assert_eq!(out, body.as_bytes(), "{digits} digits");
        }
    }
    for sign in ["", "-"] {
        let body = format!("{{\"n\":{sign}{}}}", "7".repeat(MAX_INT_DIGITS + 1));
        assert!(matches!(
            canonical_body(body.as_bytes()),
            Err(JsonError::IntTooLong(_))
        ));
    }
    // "-0" is the int 0, as in Python.
    assert_eq!(canonical_body(b"{\"n\":-0}").unwrap().1, b"{\"n\":0}");
}

#[test]
fn bodies_over_the_size_cap_are_refused_before_parsing() {
    let filler = |len: usize| {
        let mut body = b"{\"a\":\"".to_vec();
        body.resize(len - 2, b'x');
        body.extend_from_slice(b"\"}");
        body
    };
    assert!(canonical_body(&filler(MAX_BODY)).is_ok());
    assert!(canonical_body(&filler(MAX_BODY + 1)).is_err());
}

#[test]
fn errors_never_quote_the_body() {
    let secret = "sk-ant-api03-SECRETSECRET";
    for body in [
        format!("{{\"k\":\"{secret}\",\"k\":1}}"),
        format!("{{\"{secret}\":NaN}}"),
        format!("{{\"a\":\"{secret}\" trailing"),
        format!("{{\"a\":{}}}", "9".repeat(5000)),
    ] {
        let error = canonical_body(body.as_bytes()).unwrap_err();
        let text = format!("{error} {error:?}");
        assert!(!text.contains("SECRET") && !text.contains("9999"), "{text}");
    }
}
