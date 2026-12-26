use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc::{Receiver, channel};
use std::thread;

use super::*;
use crate::config;

struct Request {
    path: String,
    headers: String,
    body: Value,
}

struct Server {
    url: String,
    requests: Receiver<Request>,
}

fn read_request(stream: &TcpStream) -> Request {
    let mut reader = BufReader::new(stream);
    let mut headers = String::new();
    while !headers.ends_with("\r\n\r\n") {
        assert_ne!(reader.read_line(&mut headers).unwrap(), 0);
    }
    let headers = headers.to_lowercase();
    let length = headers
        .lines()
        .find_map(|line| line.strip_prefix("content-length: "))
        .unwrap();
    let mut body = vec![0; length.parse().unwrap()];
    reader.read_exact(&mut body).unwrap();
    Request {
        path: headers.split(' ').nth(1).unwrap().into(),
        headers,
        body: serde_json::from_slice(&body).unwrap(),
    }
}

const CUT_CONNECTION: &str = "200 Fine";

/// Answers every request with `response`, given as "status line and headers", body.
fn serve(head: &'static str, body: String) -> Server {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (sender, requests) = channel();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let request = read_request(&stream);
            // Promise more than is sent if the test asks for it
            let length = if head == CUT_CONNECTION {
                100
            } else {
                body.len()
            };
            let _ = write!(
                stream,
                "HTTP/1.1 {head}\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n{body}"
            );
            if sender.send(request).is_err() {
                return;
            }
        }
    });
    Server { url, requests }
}

fn answer(text: &str, finish_reason: &str) -> String {
    json!({ "choices": [{ "message": { "content": text }, "finish_reason": finish_reason }] })
        .to_string()
}

/// The default config, with the server as `name` and a key.
fn config_for(name: &str, url: &str) -> Config {
    let mut config = config::defaults();
    let provider = config.providers.get_mut(name).unwrap();
    provider.base_url = url.into();
    provider.timeout_secs = 5;
    if name != "ollama" {
        provider.api_key = Some("sk-secret".into());
    }
    config
}

fn run(config: &Config, name: &str, mode: Mode) -> Result<Reply> {
    let mut config = config.clone();
    config.general.provider = name.into();
    complete_with(&config, None, mode, "Fix it", "some txet", &|_| None)
}

fn error(config: &Config, name: &str) -> String {
    run(config, name, Mode::Fast).err().unwrap().to_string()
}

#[test]
fn openai_request_and_reply() {
    let server = serve("200 OK", answer("  some text\n", "stop"));
    let config = config_for("deepseek", &format!("{}/v1/", server.url));

    let reply = run(&config, "deepseek", Mode::Fast).unwrap();
    assert_eq!(reply.text, "  some text\n");
    assert_eq!(reply.provider, "deepseek");
    let request = server.requests.recv().unwrap();
    assert_eq!(request.path, "/v1/chat/completions");
    assert!(request.headers.contains("authorization: bearer sk-secret"));
    assert_eq!(
        request.body,
        json!({
            "model": "deepseek-flash",
            "messages": [
                { "role": "system", "content": "Fix it" },
                { "role": "user", "content": "some txet" },
            ],
            "stream": false,
            "thinking": { "type": "disabled" },
            "temperature": 0.3,
        })
    );

    run(&config, "deepseek", Mode::Careful).unwrap();
    let body = server.requests.recv().unwrap().body;
    assert_eq!(body["thinking"], json!({ "type": "enabled" }));
    assert_eq!(body["reasoning_effort"], "low");
    assert_eq!(body["temperature"], 0.3);
}

#[test]
fn ollama_request_and_reply() {
    let reply =
        json!({ "message": { "content": "some text" }, "done": true, "done_reason": "stop" });
    let server = serve("200 OK", reply.to_string());
    let mut config = config_for("ollama", &server.url);
    let provider = config.providers.get_mut("ollama").unwrap();
    provider.fast = toml::toml! {
        think = false
        temperature = 0.3
        keep_alive = "10m"
        options = { num_ctx = 8192 }
    };

    assert_eq!(
        run(&config, "ollama", Mode::Fast).unwrap().text,
        "some text"
    );
    let request = server.requests.recv().unwrap();
    assert_eq!(request.path, "/api/chat");
    assert!(!request.headers.contains("authorization"));
    assert_eq!(
        request.body,
        json!({
            "model": "llama3.2",
            "messages": messages("Fix it", "some txet"),
            "stream": false,
            "think": false,
            "keep_alive": "10m",
            "truncate": false,
            "shift": false,
            "options": { "temperature": 0.3, "num_ctx": 8192 },
        })
    );
}

#[test]
fn bad_key_is_returned_without_trying_the_fallback() {
    let message = format!("Wrong key sk-secret {}", "x".repeat(1000));
    let first = serve(
        "401 Unauthorized",
        json!({ "error": { "message": message } }).to_string(),
    );
    let second = serve("200 OK", answer("never", "stop"));
    let mut config = config_for("deepseek", &first.url);
    config.providers.get_mut("openai").unwrap().base_url = second.url.clone();
    config.general.fallback = vec!["openai".into()];

    let error = error(&config, "deepseek");
    assert!(error.contains("deepseek refused the API key"), "{error}");
    assert!(error.contains("Wrong key [key] xxx"), "{error}");
    assert!(!error.contains("secret") && error.len() < 500, "{error}");
    assert!(second.requests.try_recv().is_err());
}

#[test]
fn unknown_model_shows_the_providers_message() {
    let body = json!({ "error": "model 'llama3.2' not found" }).to_string();
    let server = serve("404 Not Found", body);
    let error = error(&config_for("ollama", &server.url), "ollama");
    assert!(error.contains("model 'llama3.2' not found"), "{error}");
}

#[test]
fn unavailable_providers_fall_back() {
    let good = serve("200 OK", answer("some text", "stop"));
    let closed = TcpListener::bind("127.0.0.1:0").unwrap();
    let refused = format!("http://{}", closed.local_addr().unwrap());
    drop(closed);
    let cases = [
        serve("429 Too Many Requests", "{}".into()).url,
        serve("503 Service Unavailable", "<html>".into()).url,
        refused,
        serve(CUT_CONNECTION, "{".into()).url,
    ];
    for url in cases {
        let mut config = config_for("deepseek", &url);
        config.providers.insert(
            "spare".into(),
            config_for("openai", &good.url).providers["openai"].clone(),
        );
        // A provider that already failed is not asked again
        config.general.fallback = vec!["deepseek".into(), "spare".into()];
        let reply = run(&config, "deepseek", Mode::Fast).unwrap();
        assert_eq!((&*reply.text, &*reply.provider), ("some text", "spare"));

        // Without a fallback, text never goes elsewhere
        config.general.fallback.clear();
        assert!(error(&config, "deepseek").contains("deepseek"));
    }
}

#[test]
fn every_failure_is_reported() {
    let first = serve("503 Service Unavailable", "{}".into());
    let mut config = config_for("deepseek", &first.url);
    config.general.fallback = vec!["openai".into()];
    let error = error(&config, "deepseek");
    assert!(
        error.contains("deepseek has a problem (HTTP 503)"),
        "{error}"
    );
    assert!(error.contains("no API key for openai"), "{error}");
}

#[test]
fn slow_provider_times_out() {
    // Never accepted, so the connection opens but nothing answers
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut config = config_for(
        "deepseek",
        &format!("http://{}", listener.local_addr().unwrap()),
    );
    config.providers.get_mut("deepseek").unwrap().timeout_secs = 1;
    let start = std::time::Instant::now();
    let error = error(&config, "deepseek");
    assert!(error.contains("longer than 1 seconds"), "{error}");
    assert!(start.elapsed() < Duration::from_secs(4));
}

#[test]
fn slow_body_times_out() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        read_request(&stream);
        let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: 1000\r\n\r\n");
        // Each byte arrives in time, but the whole takes too long
        while write!(stream, " ").is_ok() {
            thread::sleep(Duration::from_millis(100));
        }
    });
    let mut config = config_for("deepseek", &url);
    config.providers.get_mut("deepseek").unwrap().timeout_secs = 1;
    let error = error(&config, "deepseek");
    assert!(error.contains("longer than 1 seconds"), "{error}");
}

#[test]
fn incomplete_or_empty_answers_are_errors() {
    let thinking = "<think>The user wants</think>\n";
    for (body, expected) in [
        (answer("some te", "length"), "cut off"),
        (answer("some te", "content_filter"), "blocked"),
        (
            answer("some te", "insufficient_system_resource"),
            "overloaded",
        ),
        (answer("some te", "something_new"), "something_new"),
        (answer(" \n", "stop"), "empty"),
        (answer(thinking, "stop"), "empty"),
        (answer("<think>The user wa", "stop"), "empty"),
        ("{}".into(), "empty"),
        ("<html>Sign in</html>".into(), "isn't an AI answer"),
        (r#"{"error":{"message":"no credit"}}"#.into(), "no credit"),
    ] {
        let server = serve("200 OK", body);
        let error = error(&config_for("deepseek", &server.url), "deepseek");
        assert!(error.contains(expected), "{error}");
    }

    let cut = json!({ "message": { "content": "some te" }, "done": true, "done_reason": "length" });
    let server = serve("200 OK", cut.to_string());
    let error = error(&config_for("ollama", &server.url), "ollama");
    assert!(error.contains("cut off"), "{error}");
}

#[test]
fn thinking_is_removed_unless_the_text_has_it() {
    let reply = "<think>\nHmm\n</think>\n\nsome text";
    assert_eq!(without_thinking(reply, "some txet"), "some text");
    assert_eq!(without_thinking(reply, "<think>\nHm\n</think>"), reply);
    assert_eq!(without_thinking("a <think> b", "x"), "a <think> b");
}

#[test]
fn redirects_are_not_followed() {
    let other = serve("200 OK", answer("stolen", "stop"));
    let head: &'static str = format!("307 Temporary Redirect\r\nLocation: {}/", other.url).leak();
    for head in [head, head.replace("307", "302").leak()] {
        let server = serve(head, String::new());
        let error = error(&config_for("deepseek", &server.url), "deepseek");
        assert!(error.contains("redirects"), "{error}");
    }
    assert!(other.requests.try_recv().is_err());
}

#[test]
fn long_text_survives_both_ways() {
    let text = "Zażółć \"gęślą\"\n\tjaźń 🙂 ".repeat(8000);
    assert!(text.len() > 200_000);
    let server = serve("200 OK", answer(&text, "stop"));
    let config = config_for("deepseek", &server.url);
    let reply = complete_with(&config, None, Mode::Fast, "s", &text, &|_| None).unwrap();
    assert!(reply.text == text);
    let request = server.requests.recv().unwrap();
    assert!(request.body["messages"][1]["content"] == text);
}

#[test]
fn key_from_config_wins_over_the_environment() {
    let mut provider = config::defaults().providers["deepseek"].clone();
    let env = |name: &str| (name == "DEEPSEEK_API_KEY").then(|| "from-env\n".to_owned());
    let key = |p: &Provider| api_key("deepseek", p, &env).unwrap();
    assert_eq!(key(&provider).as_deref(), Some("from-env"));
    provider.api_key = Some(" ".into());
    assert_eq!(key(&provider).as_deref(), Some("from-env"));
    provider.api_key = Some("from-config".into());
    assert_eq!(key(&provider).as_deref(), Some("from-config"));

    provider.api_key = Some("two words".into());
    assert!(
        !api_key("deepseek", &provider, &env)
            .unwrap_err()
            .contains("words")
    );
    provider.api_key = None;
    let error = api_key("deepseek", &provider, &|_| None).unwrap_err();
    assert!(error.contains("DEEPSEEK_API_KEY"));
    // A server that needs no key
    provider.api_key_env = None;
    assert_eq!(key(&provider), None);
}

#[test]
fn ollama_models_are_listed() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut line = String::new();
        BufReader::new(&stream).read_line(&mut line).unwrap();
        assert!(line.starts_with("GET /api/tags "));
        let body = r#"{"models":[{"name":"mistral:latest"},{"name":"qwen3:4b"}]}"#;
        let length = body.len();
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Length: {length}\r\n\r\n{body}"
        )
        .unwrap();
    });
    assert_eq!(ollama_models(&url).unwrap(), ["mistral:latest", "qwen3:4b"]);
}

#[test]
fn a_provider_named_by_an_action_never_falls_back() {
    let down = serve("503 Service Unavailable", "{}".into());
    let other = serve("200 OK", answer("leaked", "stop"));
    let mut config = config_for("ollama", &down.url);
    let deepseek = config.providers.get_mut("deepseek").unwrap();
    deepseek.base_url = other.url.clone();
    deepseek.api_key = Some("sk-secret".into());
    config.general.provider = "deepseek".into();
    config.general.fallback = vec!["deepseek".into()];
    let ask = |own| complete_with(&config, own, Mode::Fast, "s", "private", &|_| None);
    let error = ask(Some("ollama")).err().unwrap().to_string();
    assert!(error.contains("ollama has a problem"), "{error}");
    assert!(other.requests.try_recv().is_err());
    assert_eq!(ask(None).unwrap().provider, "deepseek");
}

#[test]
fn text_from_servers_has_no_control_characters() {
    let nasty = "bad \u{1b}]0;PWNED\u{7}\u{1b}[31m\nred\u{9b}2J \u{202e}sk-secret";
    let is_clean = |text: &str| !text.contains(['\u{1b}', '\u{7}', '\u{9b}', '\u{202e}']);
    for (head, body) in [
        (
            "400 Bad Request",
            json!({ "error": { "message": nasty } }).to_string(),
        ),
        ("200 OK", json!({ "error": nasty }).to_string()),
        ("200 OK", answer("x", nasty)),
        (
            "200 OK",
            json!({ "choices": [{ "message": { "refusal": nasty } }] }).to_string(),
        ),
    ] {
        let server = serve(head, body);
        let error = error(&config_for("deepseek", &server.url), "deepseek");
        assert!(error.contains("PWNED") && is_clean(&error), "{error:?}");
    }
    assert_eq!(printable("Zażółć 🙂"), "Zażółć 🙂");
}

#[test]
fn environment_keys_need_https_too() {
    let mut provider = config::defaults().providers["deepseek"].clone();
    provider.base_url = "http://192.168.1.5".into();
    let error = api_key("deepseek", &provider, &|_| Some("sk-secret".into())).unwrap_err();
    assert!(
        error.contains("unencrypted") && !error.contains("secret"),
        "{error}"
    );
}

/// Not a test: `loopback_ignores_the_proxy` runs it with a proxy in the environment.
#[test]
#[ignore]
fn request_with_proxy() {
    if let Ok(url) = std::env::var("TEST_SERVER") {
        let config = config_for("ollama", &url);
        let reply = run(&config, "ollama", Mode::Fast).unwrap();
        assert_eq!(reply.text, "some text");
        assert!(ollama_models(&url).is_some());
        // Fails, but only after asking the proxy
        let _ = run(
            &config_for("ollama", "http://ai.example.test"),
            "ollama",
            Mode::Fast,
        );
    }
}

#[test]
fn loopback_ignores_the_proxy() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut first = [0; 4];
            stream.peek(&mut first).unwrap();
            let body = if &first == b"POST" {
                read_request(&stream);
                r#"{"message":{"content":"some text"},"done":true}"#
            } else {
                BufReader::new(&stream)
                    .read_line(&mut String::new())
                    .unwrap();
                r#"{"models":[]}"#
            };
            let length = body.len();
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n{body}"
            );
        }
    });
    let proxy = TcpListener::bind("127.0.0.1:0").unwrap();
    let proxy_url = format!("http://{}", proxy.local_addr().unwrap());
    let (sender, asked) = channel();
    thread::spawn(move || {
        for stream in proxy.incoming() {
            let mut stream = stream.unwrap();
            let mut line = String::new();
            BufReader::new(&stream).read_line(&mut line).unwrap();
            sender.send(line).unwrap();
            let _ = write!(stream, "HTTP/1.1 502 No\r\n\r\n");
        }
    });
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "provider::tests::request_with_proxy",
            "--exact",
            "--ignored",
        ])
        .env("TEST_SERVER", url)
        .env("http_proxy", &proxy_url)
        .env("HTTP_PROXY", &proxy_url)
        .env_remove("NO_PROXY")
        .env_remove("no_proxy")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let asked: Vec<String> = asked.try_iter().collect();
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert!(asked[0].contains("ai.example.test"), "{asked:?}");
}
