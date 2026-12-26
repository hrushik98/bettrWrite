use super::*;

const FILE: &str = "/x/config.toml";

fn check(text: &str) -> String {
    let path = Path::new(FILE);
    let result = parse(text, path).and_then(|config| validate(&config, path));
    result.unwrap_err().to_string()
}

fn mode_of(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[test]
fn defaults_are_valid_and_survive_rendering() {
    let mut config = defaults();
    validate(&config, Path::new(FILE)).unwrap();
    assert_eq!(parse(&render(&config), Path::new(FILE)).unwrap(), config);

    config.general.dictionary = vec!["O\"Neil".into(), "naïve".into()];
    config.general.fallback = vec!["openai".into()];
    config.hotkeys.undo = None;
    config.actions[0].prompt = "Two\nlines with \\ and '''quotes'''\t\"\"\"".into();
    config.actions[1].preview = Some(true);
    let odd = config.providers["ollama"].clone();
    config.providers.insert("my own.server".into(), odd);
    assert_eq!(parse(&render(&config), Path::new(FILE)).unwrap(), config);
}

#[test]
fn errors_say_what_to_fix() {
    let base = render(&defaults());
    for (from, to, expected) in [
        (
            "provider = \"deepseek\"",
            "provider = \"depseek\"",
            "Use one of: deepseek, ollama, openai",
        ),
        ("fallback = []", "fallback = [\"groq\"]", "\"groq\""),
        (
            "id = \"formal\"",
            "id = \"fix\"",
            "two actions have the id \"fix\"",
        ),
        (
            "id = \"formal\"",
            "id = \" \"",
            "action 4 (\"Make formal\")",
        ),
        (
            "id = \"formal\"",
            "id = \"formal\"\nprovider = \"x\"",
            "action \"formal\"",
        ),
        (
            "https://api.deepseek.com",
            "api.deepseek.com",
            "[providers.deepseek]: `base_url`",
        ),
        (
            "https://api.deepseek.com",
            "file:///etc",
            "[providers.deepseek]: `base_url`",
        ),
        (
            "https://api.deepseek.com",
            "https://",
            "[providers.deepseek]: `base_url`",
        ),
        (
            "preview = false",
            "previw = false",
            "line 14: unknown field `previw`",
        ),
        (
            "mode = \"careful\"",
            "mode = \"slow\"",
            "unknown variant `slow`",
        ),
    ] {
        assert!(base.contains(from), "{from}");
        let error = check(&base.replacen(from, to, 1));
        assert!(error.contains(FILE), "{error}");
        assert!(error.contains(expected), "{error}");
    }
}

#[test]
fn errors_never_contain_a_key() {
    for text in [
        "[providers.deepseek]\napi_key = sk-secret",
        "[providers.deepseek]\napi_key = \"sk-secret",
        "[providers.deepseek]\napi_key = \"sk-secret\" x",
        "[providers.deepseek]\napi_key = \"sk-secret\"\napi_key = \"sk-secret\"",
        "[providers.deepseek]\nkind = \"openai\"\nbase_url = \"\"\nmodel = \"\"\ntimeout_secs = \"sk-secret\"",
        "[providers.deepseek]\nkind = \"sk-secret\"",
        "[providers.deepseek]\nsk-secret = 1",
        "[providers]\ndeepseek = \"sk-secret \\\" sk-secret\"",
        "providers = \"sk-secret\"",
        "api_key: sk-secret",
    ] {
        let error = check(text);
        assert!(!error.contains("secret"), "{error}");
        assert!(error.contains(", line "), "{error}");
    }
    let base = render(&defaults());
    let error = check(&base.replacen("\"deepseek\"", "\"sk-secret\"", 1));
    assert!(!error.contains("secret"), "{error}");
}

#[test]
fn missing_file_points_to_setup() {
    let dir = tempfile::tempdir().unwrap();
    let error = load_from(&dir.path().join("config.toml")).unwrap_err();
    assert!(error.to_string().contains("bettrwrite setup"));
}

#[test]
fn update_keeps_comments_and_everything_else() {
    let text = r#"# mine
[general]
# my choice
provider = "deepseek" # best one
dictionary = ["Foo"]

[providers.deepseek]
kind = "openai"
base_url = "https://api.deepseek.com" # official
model = "old" # my model
api_key = "sk-old"

[providers.deepseek.fast]
temperature = 0.1 # cold

[[actions]] # only one
id = "mine"
name = "Mine"
prompt = "Do it"
"#;
    let path = Path::new(FILE);
    let mut config = parse(text, path).unwrap();
    assert_eq!(update(text, &config, path).unwrap(), text);

    let deepseek = config.providers.get_mut("deepseek").unwrap();
    deepseek.model = "new".into();
    deepseek.api_key = None;
    deepseek.api_key_env = Some("KEY".into());
    let expected = text
        .replace("\"old\"", "\"new\"")
        .replace("api_key = \"sk-old\"", "api_key_env = \"KEY\"");
    assert_eq!(update(text, &config, path).unwrap(), expected);

    config.general.provider = "openai".into();
    let openai = defaults().providers.remove("openai").unwrap();
    config.providers.insert("openai".into(), openai);
    let updated = update(text, &config, path).unwrap();
    for kept in [
        "# mine",
        "# my choice\nprovider",
        "\"openai\" # best one",
        "0.1 # cold",
        "# only one",
    ] {
        assert!(updated.contains(kept), "{updated}");
    }
    assert_eq!(parse(&updated, path).unwrap(), config);

    // Sections that don't exist yet
    let minimal = "[[actions]]\nid = \"a\"\nname = \"A\"\nprompt = \"P\"\n";
    config.general.dictionary.clear();
    config.actions = parse(minimal, path).unwrap().actions;
    let updated = update(minimal, &config, path).unwrap();
    assert_eq!(parse(&updated, path).unwrap(), config);
}

#[test]
fn writes_are_private_and_follow_symlinks() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("a/bettrwrite");
    create_private_dir(&folder).unwrap();
    assert_eq!(mode_of(&folder), 0o700);

    let file = folder.join("config.toml");
    write_atomic(&file, b"one", 0o600).unwrap();
    assert_eq!(mode_of(&file), 0o600);

    let link = folder.join("link");
    std::os::unix::fs::symlink(&file, &link).unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
    write_atomic(&link, b"two", 0o600).unwrap();
    assert_eq!(fs::read(&file).unwrap(), b"two");
    assert_eq!(mode_of(&file), 0o600);
    assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
    // No temporary files left
    assert_eq!(fs::read_dir(&folder).unwrap().count(), 2);

    fs::set_permissions(&folder, fs::Permissions::from_mode(0o755)).unwrap();
    create_private_dir(&folder).unwrap();
    assert_eq!(mode_of(&folder), 0o700);
    let error = write_atomic(&folder.join("no/file"), b"x", 0o600).unwrap_err();
    assert!(error.to_string().contains("Can't write"));
}

#[test]
fn keys_need_https_except_on_this_computer() {
    let path = Path::new(FILE);
    let mut config = defaults();
    let mut check = |url: &str, key: Option<&str>| {
        let provider = config.providers.get_mut("openai").unwrap();
        provider.base_url = url.into();
        provider.api_key = key.map(Into::into);
        validate(&config, path).map_err(|error| error.to_string())
    };
    for url in [
        "https://ai.example.test/v1",
        "http://localhost:8080",
        "http://LOCALHOST",
        "http://127.0.0.1:1234/v1",
        "http://127.8.8.8",
        "http://[::1]:80",
        "http://[::ffff:127.0.0.1]",
    ] {
        assert_eq!(check(url, Some("sk-secret")), Ok(()), "{url}");
    }
    for url in [
        "http://ai.example.test",
        "http://192.168.1.5",
        "http://10.0.0.1",
        "http://localhost.example.test",
        "http://127.0.0.1.example.test",
        "http://localhost@example.test",
        "http://127.0.0.1:80@example.test",
        "http://0.0.0.0",
    ] {
        let error = check(url, Some("sk-secret")).unwrap_err();
        assert!(
            error.contains("[providers.openai]") && error.contains("https://"),
            "{error}"
        );
        assert!(!error.contains("secret"), "{error}");
        assert_eq!(check(url, None), Ok(()), "{url}");
        assert_eq!(check(url, Some(" ")), Ok(()), "{url}");
    }
}

#[test]
fn writes_create_the_file_behind_a_link() {
    let dir = tempfile::tempdir().unwrap();
    let at = |name: &str| dir.path().join(name);
    fs::create_dir(at("dot")).unwrap();
    std::os::unix::fs::symlink("second", at("first")).unwrap();
    std::os::unix::fs::symlink("dot/file", at("second")).unwrap();
    write_atomic(&at("first"), b"x", 0o600).unwrap();
    assert_eq!(fs::read(at("dot/file")).unwrap(), b"x");
    assert!(at("first").is_symlink() && at("second").is_symlink());

    std::os::unix::fs::symlink("loop", at("loop")).unwrap();
    assert!(write_atomic(&at("loop"), b"x", 0o600).is_err());
    assert!(at("loop").is_symlink());
}
