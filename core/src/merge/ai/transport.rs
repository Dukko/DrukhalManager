use super::*;

#[derive(Debug, Clone, Copy)]
pub(super) struct Capabilities {
    thinking: bool,
    effort: bool,
    structured_output: bool,
    fallbacks: bool,
    stream_options: bool,
    max_output_tokens: bool,
    store: bool,
    /// OpenRouter's unified `reasoning.effort`, when it should be sent.
    pub(super) reasoning: Option<&'static str>,
}

impl Capabilities {
    pub(super) fn full(model: &str) -> Self {
        Self {
            thinking: true,
            effort: true,
            structured_output: true,
            fallbacks: has_fallback(model),
            stream_options: true,
            max_output_tokens: true,
            store: true,
            reasoning: None,
        }
    }

    fn minimal() -> Self {
        Self {
            thinking: false,
            effort: false,
            structured_output: false,
            fallbacks: false,
            stream_options: false,
            max_output_tokens: false,
            store: false,
            reasoning: None,
        }
    }
}

/// What a model can take in and give back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Limits {
    pub(super) max_input: u64,
    pub(super) max_output: u64,
    /// The model's whole window, when known; input and output share it.
    pub(super) context: Option<u64>,
}

/// How much a request may reason, as OpenRouter's share of `max_tokens`
/// (medium is about half, low about a fifth).
pub(super) const REASONING_EFFORT: &str = "medium";
pub(super) const RETRY_REASONING_EFFORT: &str = "low";
/// Room left for reasoning on top of the answer. Reasoning tokens count
/// against `max_tokens`, so without this a long prompt starves the answer.
pub(super) const REASONING_ALLOWANCE: u64 = 24_000;
/// The fewest tokens an answer is given room for.
pub(super) const MIN_ANSWER_TOKENS: u64 = 8192;

/// The `max_tokens` to ask for, and the most the model could give on a retry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Budget {
    pub(super) tokens: u64,
    pub(super) retry_tokens: u64,
}

/// Documented limits per provider/model; for OpenRouter, the model's real ones
/// when its list can be read.
pub(super) fn model_limits(provider: &Provider) -> Limits {
    match provider {
        Provider::Anthropic { .. } => Limits {
            max_input: 185_000,
            max_output: 64_000,
            context: None,
        },
        Provider::OpenAiCompatible { base_url, model, api_key, .. } => {
            let known = is_openrouter(base_url).then(|| openrouter_limits(base_url, model, api_key)).flatten();
            known.unwrap_or(Limits {
                max_input: 115_000,
                max_output: 32_768,
                context: None,
            })
        }
    }
}

pub fn is_openrouter(base_url: &str) -> bool {
    normalized_origin(base_url).as_deref() == Some("https://openrouter.ai")
}

fn is_loopback_host(host: &str) -> bool {
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    let bare = host.strip_prefix('[').and_then(|s| s.strip_suffix(']')).unwrap_or(host);
    bare.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

fn is_tailscale_ipv4(ip: std::net::Ipv4Addr) -> bool {
    let [a, b, _, _] = ip.octets();
    a == 100 && (64..=127).contains(&b)
}

fn is_tailscale_host(host: &str) -> bool {
    let bare = host.strip_prefix('[').and_then(|s| s.strip_suffix(']')).unwrap_or(host);
    if let Ok(ip) = bare.parse::<std::net::IpAddr>() {
        return match ip {
            std::net::IpAddr::V4(v4) => is_tailscale_ipv4(v4),
            std::net::IpAddr::V6(v6) => {
                let segs = v6.segments();
                (segs[0] == 0xfd7a && segs[1] == 0x115c && segs[2] == 0xa1e0) || v6.to_ipv4_mapped().is_some_and(is_tailscale_ipv4)
            }
        };
    }
    let lower = bare.trim_end_matches('.').to_ascii_lowercase();
    lower.ends_with(".ts.net") && lower.len() > ".ts.net".len() && !lower.starts_with('.') && !lower.contains("..")
}

/// Validates an OpenAI-compatible `base_url` and returns its canonical
/// `scheme://host[:port]` origin. Remote hosts must use `https://`; plain
/// `http://` is restricted to loopback (`localhost`, `127.0.0.1`, `[::1]`) and
/// Tailscale endpoints (`*.ts.net`, `100.64.0.0/10`, `fd7a:115c:a1e0::/48`).
pub fn validate_base_url(base_url: &str) -> Result<String, String> {
    let trimmed = base_url.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) || trimmed.contains('#') || trimmed.contains('?') {
        return Err(t!("Enter a valid http:// or https:// base URL."));
    }
    let uri: ureq::http::Uri = trimmed.parse().map_err(|_| t!("Enter a valid http:// or https:// base URL."))?;
    let scheme = uri
        .scheme_str()
        .map(str::to_ascii_lowercase)
        .ok_or_else(|| t!("Enter a valid http:// or https:// base URL."))?;
    if scheme != "http" && scheme != "https" {
        return Err(t!("AI base URLs must use https:// or http://."));
    }
    let Some(authority) = uri.authority() else {
        return Err(t!("Enter a valid http:// or https:// base URL."));
    };
    if authority.as_str().contains('@') {
        return Err(t!("Do not embed credentials in the AI base URL."));
    }
    let host_str = authority.host();
    if host_str.is_empty() {
        return Err(t!("Enter a valid http:// or https:// base URL."));
    }
    if scheme == "http" && !is_loopback_host(host_str) && !is_tailscale_host(host_str) {
        return Err(t!(
            "Remote AI endpoints must use https:// (plain http:// is only allowed for localhost and Tailscale)."
        ));
    }
    let host_lower = host_str.to_ascii_lowercase();
    let default_port = if scheme == "https" { 443 } else { 80 };
    let port = authority.port_u16().filter(|&p| p != default_port);
    Ok(match port {
        Some(p) => format!("{scheme}://{host_lower}:{p}"),
        None => format!("{scheme}://{host_lower}"),
    })
}

/// Canonical `scheme://host[:port]` origin for `base_url`, or `None` when
/// `base_url` is invalid or uses cleartext non-loopback HTTP.
pub fn normalized_origin(base_url: &str) -> Option<String> {
    validate_base_url(base_url).ok()
}

/// Reads every model's limits from an OpenRouter model list: its context
/// length and, when the top provider states one, the most it will complete.
pub(super) fn listed_limits(list: &Value) -> std::collections::HashMap<String, Limits> {
    let Some(entries) = list["data"].as_array() else {
        return Default::default();
    };
    entries
        .iter()
        .filter_map(|m| {
            let id = m["id"].as_str()?;
            let context = m["context_length"].as_u64().filter(|&c| c > 0)?;
            let stated = m.pointer("/top_provider/max_completion_tokens").and_then(Value::as_u64).filter(|&n| n > 0);
            Some((
                id.to_owned(),
                Limits {
                    max_input: context / 8 * 7,
                    max_output: stated.unwrap_or(32_768).min(context),
                    context: Some(context),
                },
            ))
        })
        .collect()
}

#[derive(Default)]
pub(super) struct LimitsCache {
    models: std::collections::HashMap<String, Limits>,
    loaded: bool,
    failed_at: Option<std::time::Instant>,
}

/// How long after a failed model-list fetch before trying again.
pub(super) const LIMITS_RETRY_AFTER: Duration = Duration::from_secs(120);

/// The model's limits from OpenRouter's list, fetched once and kept in memory.
/// `None` when the list can't be read or doesn't have the model.
pub(super) fn openrouter_limits(base_url: &str, model: &str, api_key: &str) -> Option<Limits> {
    static CACHE: OnceLock<std::sync::Mutex<LimitsCache>> = OnceLock::new();
    let mut cache = CACHE.get_or_init(Default::default).lock().ok()?;
    if !cache.loaded && cache.failed_at.is_none_or(|t| t.elapsed() > LIMITS_RETRY_AFTER) {
        match fetch_model_list(base_url, api_key) {
            Some(list) => {
                cache.models = listed_limits(&list);
                cache.loaded = true;
                cache.failed_at = None;
            }
            None => cache.failed_at = Some(std::time::Instant::now()),
        }
    }
    cache.models.get(model).copied()
}

pub(super) fn base_root(base_url: &str) -> &str {
    let root = base_url.trim().trim_end_matches('/');
    let root = root
        .strip_suffix("/chat/completions")
        .or_else(|| root.strip_suffix("/responses"))
        .unwrap_or(root);
    root.trim_end_matches('/')
}

pub(super) fn models_url(base_url: &str) -> String {
    format!("{}/models", base_root(base_url))
}

pub(super) fn fetch_model_list(base_url: &str, api_key: &str) -> Option<Value> {
    validate_base_url(base_url).ok()?;
    let url = models_url(base_url);
    let mut request = model_list_agent().get(&url);
    if !api_key.is_empty() {
        request = request.header("authorization", &format!("Bearer {}", api_key.trim()));
    }
    let mut response = request.call().ok()?;
    if response.status() != 200 {
        return None;
    }
    response.body_mut().read_json().ok()
}

/// The longest version of the object in a prompt, in tokens: the merged
/// answer is about that long. `None` when the prompt has no version blocks.
pub(super) fn largest_version_tokens(prompt: &str) -> Option<u64> {
    let mut largest = None;
    let mut rest = prompt;
    while let Some(open) = rest.find("\n<") {
        let after = &rest[open + 2..];
        let name_end = after.find(['-', ' ', '>', '\n']).unwrap_or(after.len());
        let name = &after[..name_end];
        let Some(close) = after.find(&format!("</{name}-")) else {
            rest = after;
            continue;
        };
        if matches!(name, "mod" | "vanilla" | "result" | "original" | "game") {
            largest = largest.max(Some(tokens(&after[..close])));
        }
        rest = &after[close..];
    }
    largest
}

/// Computes `max_tokens` from the prompt size and model limits, failing early
/// with an actionable message if the input exceeds the model's context budget.
pub(super) fn output_budget(provider: &Provider, system: &str, prompt: &str) -> Result<Budget, String> {
    budget_for(model_limits(provider), provider.model_name(), system, prompt)
}

pub(super) fn budget_for(limits: Limits, model: &str, system: &str, prompt: &str) -> Result<Budget, String> {
    let est_in = tokens(system) + tokens(prompt);
    if est_in > limits.max_input {
        return Err(tf!(
            "This merge is too large for {model} (~{tokens} input tokens, limit {limit}); try splitting it into individual objects or merging two versions at a time.",
            model = model,
            tokens = est_in,
            limit = limits.max_input
        ));
    }
    let answer = match largest_version_tokens(prompt) {
        Some(largest) => (largest + largest / 4 + 1024).max(MIN_ANSWER_TOKENS),
        None => tokens(prompt) / 2 + 8192,
    };
    let room = limits.context.map_or(u64::MAX, |c| c.saturating_sub(est_in)).min(limits.max_output);
    Ok(Budget {
        tokens: (answer + REASONING_ALLOWANCE).min(room),
        retry_tokens: room,
    })
}

fn error_message(reply: &Value) -> &str {
    reply
        .pointer("/error/message")
        .or_else(|| reply.get("error"))
        .or_else(|| reply.get("message"))
        .and_then(Value::as_str)
        .unwrap_or_default()
}

pub(super) fn is_unsupported_param_error(status: u16, reply: &Value) -> bool {
    if !matches!(status, 400 | 422) {
        return false;
    }
    let msg = error_message(reply).to_ascii_lowercase();
    if msg.contains("extra_forbidden") || msg.contains("extra fields") {
        return true;
    }
    let names_an_optional_field = [
        "thinking",
        "effort",
        "output_config",
        "response_format",
        "stream_options",
        "reasoning",
        "fallbacks",
        "json_schema",
        "max_output_tokens",
        "store",
        "text.format",
    ]
    .iter()
    .any(|p| msg.contains(p));
    let names_a_field = msg.contains("parameter") || msg.contains("field") || msg.contains("argument") || msg.contains("property");
    let rejects_it = msg.contains("unsupported")
        || msg.contains("not supported")
        || msg.contains("doesn't support")
        || msg.contains("does not support")
        || msg.contains("unknown")
        || msg.contains("unexpected")
        || msg.contains("unrecognized")
        || msg.contains("not permitted")
        || msg.contains("forbidden");
    (names_an_optional_field && rejects_it) || (names_a_field && rejects_it)
}

#[cfg(test)]
pub(super) fn complete(provider: &Provider, system: &str, prompt: &str, on: &mut dyn FnMut(Progress)) -> Result<Merged, String> {
    complete_cancellable(provider, system, prompt, None, on)
}

pub(super) fn complete_cancellable(
    provider: &Provider,
    system: &str,
    prompt: &str,
    cancel: Option<&CancelToken>,
    on: &mut dyn FnMut(Progress),
) -> Result<Merged, String> {
    complete_as(provider, Reply::Merge, system, prompt, cancel, on)
}

pub(super) fn complete_as(
    provider: &Provider,
    reply: Reply,
    system: &str,
    prompt: &str,
    cancel: Option<&CancelToken>,
    on: &mut dyn FnMut(Progress),
) -> Result<Merged, String> {
    let current = INSTRUCTIONS.read().map(|s| s.clone()).unwrap_or_default();
    let system = with_instructions(system, &current);
    let budget = output_budget(provider, &system, prompt)?;
    let max_tokens = budget.tokens;
    let req_hash = &crate::merge::ai_cache::sha256_hex(&format!("{system}\n{prompt}"))[..12];
    // Who was asked and what it cost; never the prompt or the key.
    let who = match provider {
        Provider::Anthropic { model, .. } => format!("Claude {model}"),
        Provider::OpenAiCompatible { base_url, model, .. } => format!("{model} at {}", host(base_url)),
    };
    let started = std::time::Instant::now();
    let result = match provider {
        Provider::Anthropic { api_key, model } => merge_anthropic(api_key, model, &system, prompt, max_tokens, reply, cancel, on),
        Provider::OpenAiCompatible { base_url, model, api_key, api } => match api {
            OpenAiApi::ChatCompletions => merge_openai(base_url, model, api_key, &system, prompt, max_tokens, budget.retry_tokens, reply, cancel, on),
            OpenAiApi::Responses => merge_responses(base_url, model, api_key, &system, prompt, max_tokens, budget.retry_tokens, reply, cancel, on),
        },
    };
    // The stream parsers can only say the reply was cut off; name the model
    // and the way out here, where it is known.
    let result = result.map_err(|e| {
        if e == t!("The merged result was too long and got cut off.") {
            tf!(
                "{model} hit its output limit before finishing the merge. Try again, choose a model with a larger output limit, or merge this object by hand.",
                model = provider.model_name()
            )
        } else if e == t!("The merged result was too long and got cut off while the model was still reasoning.") {
            tf!(
                "{model} spent its output limit thinking and didn't finish the merge. Try again, pick a non-reasoning or larger model, or merge this object by hand.",
                model = provider.model_name()
            )
        } else {
            e
        }
    });
    let took = started.elapsed().as_secs_f32();
    match &result {
        Ok(Merged { usage: Some(u), .. }) => {
            let cost = u.cost.map(|c| format!(" cost=${c:.4}")).unwrap_or_default();
            crate::diagnostics::log!("ai", "{who} hash={req_hash} in={} out={}{cost} took={took:.1}s outcome=ok", u.input, u.output);
        }
        Ok(_) => crate::diagnostics::log!("ai", "{who} hash={req_hash} took={took:.1}s outcome=ok"),
        Err(e) => {
            let outcome = if cancel.is_some_and(CancelToken::is_cancelled) {
                "cancelled"
            } else {
                "error"
            };
            crate::diagnostics::log!("ai", "{who} hash={req_hash} took={took:.1}s outcome={outcome} ({})", summarize_error_for_log(e));
        }
    }
    result
}

/// Condenses an AI error into a bounded, scrubbed summary for diagnostics logs
/// so echoed provider bodies, scripts, or tokens are never written verbatim.
pub(super) fn summarize_error_for_log(err: &str) -> String {
    let single = err.split_whitespace().collect::<Vec<_>>().join(" ");
    if single.contains("rejected the API key") {
        return "auth rejected (401/403)".to_owned();
    }
    if single.contains("Rate limited") {
        return "rate limited (429)".to_owned();
    }
    if let Some((_, rest)) = single.split_once("error ")
        && let Some((code, _)) = rest.split_once(':')
        && code.trim().bytes().all(|b| b.is_ascii_digit())
        && !code.trim().is_empty()
    {
        return format!("http error {}", code.trim());
    }
    if single.contains("too long and got cut off") {
        return "output cut off".to_owned();
    }
    if single.contains("declined to merge") {
        return "model declined".to_owned();
    }
    if single.contains("Could not reach") {
        return "network error".to_owned();
    }
    if single.contains("reported an error:") {
        return "provider stream error".to_owned();
    }
    if single.contains("Unreadable reply") || single.contains("Unreadable event") {
        return "unreadable provider response".to_owned();
    }
    let scrubbed = crate::diagnostics::scrub_line(&single);
    if scrubbed.len() <= 120 {
        scrubbed
    } else {
        let mut end = 120;
        while end > 0 && !scrubbed.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}...", &scrubbed[..end])
    }
}

/// The host of a provider's URL, which is all the log needs of it.
pub(super) fn host(url: &str) -> String {
    let trimmed = url.trim();
    if let Ok(uri) = trimmed.parse::<ureq::http::Uri>()
        && let Some(auth) = uri.authority()
    {
        let h = auth.host().to_ascii_lowercase();
        return match auth.port_u16() {
            Some(p) => format!("{h}:{p}"),
            None => h,
        };
    }
    let rest = trimmed.split_once("://").map_or(trimmed, |(_, r)| r);
    let auth = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    auth.rsplit_once('@').map_or(auth, |(_, h)| h).to_ascii_lowercase()
}

/// Whether a declined request can be retried on another model by the API.
/// Haiku has no server-side fallback, and mustn't be sent the parameter.
pub(super) fn has_fallback(model: &str) -> bool {
    !model.starts_with("claude-haiku")
}

pub(super) fn anthropic_body(model: &str, system: &str, prompt: &str, max_tokens: u64, reply: Reply, caps: Capabilities) -> Value {
    let mut body = json!({
        "model": model,
        "max_tokens": max_tokens,
        "stream": true,
        "system": system,
        "messages": [{"role": "user", "content": prompt}]
    });
    if caps.thinking {
        body["thinking"] = json!({"type": "adaptive", "display": "summarized"});
    }
    if caps.effort || caps.structured_output {
        let mut cfg = json!({});
        if caps.effort {
            cfg["effort"] = json!("high");
        }
        if caps.structured_output {
            cfg["format"] = json!({"type": "json_schema", "schema": schema(reply)});
        }
        body["output_config"] = cfg;
    }
    if caps.fallbacks {
        body["fallbacks"] = json!("default");
    }
    body
}

#[allow(clippy::too_many_arguments)]
pub(super) fn merge_anthropic(
    api_key: &str,
    model: &str,
    system: &str,
    prompt: &str,
    max_tokens: u64,
    reply: Reply,
    cancel: Option<&CancelToken>,
    on: &mut dyn FnMut(Progress),
) -> Result<Merged, String> {
    let mut caps = Capabilities::full(model);
    loop {
        let body = anthropic_body(model, system, prompt, max_tokens, reply, caps);
        let mut response = with_backoff(cancel, on, || {
            let mut request = agent()
                .post(ANTHROPIC_URL)
                .header("x-api-key", api_key.trim())
                .header("anthropic-version", API_VERSION);
            if caps.fallbacks {
                request = request.header("anthropic-beta", FALLBACK_BETA);
            }
            request.send_json(&body).map_err(|e| format!("Could not reach the Claude API: {e}"))
        })?;
        let status = response.status().as_u16();
        if status != 200 {
            let reply: Value = response.body_mut().read_json().unwrap_or(Value::Null);
            if (caps.thinking || caps.effort || caps.structured_output || caps.fallbacks) && is_unsupported_param_error(status, &reply) {
                caps = Capabilities::minimal();
                continue;
            }
            return Err(http_error("The Claude API", status, &reply));
        }
        return anthropic_stream(stream_reader(response.into_body(), cancel), claude_price(model), reply, cancel, on);
    }
}

/// Times a rate-limited, overloaded, or transient request is tried again.
pub(super) const RETRIES: u32 = 4;

/// Sends the request, waiting and trying again on 429/500/502/503/504/529 or
/// transport errors with exponential backoff + jitter (or `retry-after`).
pub(super) fn with_backoff(
    cancel: Option<&CancelToken>,
    on: &mut dyn FnMut(Progress),
    mut send: impl FnMut() -> Result<ureq::http::Response<ureq::Body>, String>,
) -> Result<ureq::http::Response<ureq::Body>, String> {
    let mut attempt = 0;
    loop {
        if cancel.is_some_and(CancelToken::is_cancelled) {
            return Err("Cancelled".into());
        }
        match send() {
            Ok(response) => {
                let status = response.status().as_u16();
                if !matches!(status, 429 | 500 | 502 | 503 | 504 | 529) || attempt >= RETRIES {
                    return Ok(response);
                }
                let asked = response
                    .headers()
                    .get("retry-after")
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.trim().parse::<u64>().ok());
                let wait = backoff_with_jitter(attempt, asked);
                on(Progress::Thinking(format!(
                    "\nThe provider is busy (error {status}); trying again in {} seconds.\n",
                    wait.as_secs()
                )));
                sleep_cancellable(wait, cancel)?;
                attempt += 1;
            }
            Err(e) => {
                if attempt >= RETRIES {
                    return Err(e);
                }
                let wait = backoff_with_jitter(attempt, None);
                on(Progress::Thinking(format!(
                    "\nConnection problem ({e}); trying again in {} seconds.\n",
                    wait.as_secs()
                )));
                sleep_cancellable(wait, cancel)?;
                attempt += 1;
            }
        }
    }
}

pub(super) fn sleep_cancellable(wait: Duration, cancel: Option<&CancelToken>) -> Result<(), String> {
    let step = Duration::from_millis(100);
    let mut left = wait;
    while !left.is_zero() {
        if cancel.is_some_and(CancelToken::is_cancelled) {
            return Err("Cancelled".into());
        }
        let d = left.min(step);
        std::thread::sleep(d);
        left = left.saturating_sub(d);
    }
    Ok(())
}

pub(super) fn backoff(attempt: u32, asked: Option<u64>) -> Duration {
    Duration::from_secs(asked.unwrap_or(5 << attempt).clamp(1, 120))
}

pub(super) fn backoff_with_jitter(attempt: u32, asked: Option<u64>) -> Duration {
    let base = backoff(attempt, asked);
    if asked.is_some() {
        return base;
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    // +0..25% jitter
    let extra_ms = (base.as_millis() as u64 * (nanos % 250) as u64) / 1000;
    (base + Duration::from_millis(extra_ms)).min(Duration::from_secs(120))
}

/// The most a reply may stream, so a misbehaving endpoint can't feed memory forever.
pub(super) const MAX_STREAM_BYTES: u64 = 32 * 1024 * 1024;
/// The longest line, and the longest event's data, read from a stream.
pub(super) const MAX_LINE_BYTES: usize = 4 * 1024 * 1024;
/// The most reasoning text one reply may stream.
pub(super) const MAX_THINKING_BYTES: usize = 8 * 1024 * 1024;
/// How often a waiting stream read looks at the cancel token.
pub(super) const CANCEL_POLL: Duration = Duration::from_millis(50);

/// Reads a reply body on its own thread, so a read that is waiting on a
/// silent server can still be cancelled. The thread ends when the body does,
/// when the server closes the connection, or when the request times out.
pub(super) struct CancellableReader {
    chunks: std::sync::mpsc::Receiver<std::io::Result<Vec<u8>>>,
    pending: Vec<u8>,
    taken: usize,
    cancel: CancelToken,
}

impl CancellableReader {
    fn spawn(mut source: impl Read + Send + 'static, cancel: CancelToken) -> Self {
        let (sender, chunks) = std::sync::mpsc::sync_channel(8);
        std::thread::spawn(move || {
            let mut buf = vec![0; 16 * 1024];
            loop {
                let chunk = match source.read(&mut buf) {
                    Ok(0) => return,
                    Ok(n) => Ok(buf[..n].to_vec()),
                    Err(e) => Err(e),
                };
                let failed = chunk.is_err();
                if sender.send(chunk).is_err() || failed {
                    return;
                }
            }
        });
        Self {
            chunks,
            pending: Vec::new(),
            taken: 0,
            cancel,
        }
    }
}

impl Read for CancellableReader {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        use std::sync::mpsc::RecvTimeoutError;
        while self.taken == self.pending.len() {
            if self.cancel.is_cancelled() {
                return Err(std::io::Error::other("Cancelled"));
            }
            match self.chunks.recv_timeout(CANCEL_POLL) {
                Ok(chunk) => {
                    self.pending = chunk?;
                    self.taken = 0;
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return Ok(0),
            }
        }
        let n = out.len().min(self.pending.len() - self.taken);
        out[..n].copy_from_slice(&self.pending[self.taken..self.taken + n]);
        self.taken += n;
        Ok(n)
    }
}

/// A reply body to read as it streams: capped at [`MAX_STREAM_BYTES`], and
/// stopping promptly when `cancel` is set.
pub(super) fn stream_reader(body: ureq::Body, cancel: Option<&CancelToken>) -> Box<dyn BufRead> {
    let reader = body.into_with_config().limit(MAX_STREAM_BYTES).reader();
    match cancel {
        Some(cancel) => Box::new(std::io::BufReader::new(CancellableReader::spawn(reader, cancel.clone()))),
        None => Box::new(std::io::BufReader::new(reader)),
    }
}

pub(super) fn read_error(e: &std::io::Error, cancel: Option<&CancelToken>) -> String {
    if cancel.is_some_and(CancelToken::is_cancelled) {
        return "Cancelled".into();
    }
    let over_limit = e
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<ureq::Error>())
        .is_some_and(|inner| matches!(inner, ureq::Error::BodyExceedsLimit(_)));
    if over_limit {
        format!(
            "The AI provider's reply is longer than {} MiB, so it was cut off.",
            MAX_STREAM_BYTES / (1024 * 1024)
        )
    } else {
        format!("The connection broke off: {e}")
    }
}

pub(super) fn line_too_long() -> String {
    format!(
        "The AI provider sent a line longer than {} MiB, so the reply was cut off.",
        MAX_LINE_BYTES / (1024 * 1024)
    )
}

/// Appends the next line, without its newline, to `line`; false at the end
/// of the stream.
pub(super) fn read_capped_line(reader: &mut impl BufRead, line: &mut Vec<u8>, cancel: Option<&CancelToken>) -> Result<bool, String> {
    loop {
        let buf = reader.fill_buf().map_err(|e| read_error(&e, cancel))?;
        if buf.is_empty() {
            return Ok(!line.is_empty());
        }
        let (take, end) = match buf.iter().position(|&b| b == b'\n') {
            Some(i) => (i + 1, true),
            None => (buf.len(), false),
        };
        if line.len() + take > MAX_LINE_BYTES {
            return Err(line_too_long());
        }
        line.extend_from_slice(&buf[..take]);
        reader.consume(take);
        if end {
            line.pop();
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            return Ok(true);
        }
    }
}

/// Adds `added` bytes of reasoning to `total`, failing past [`MAX_THINKING_BYTES`].
pub(super) fn count_thinking(total: &mut usize, added: usize) -> Result<(), String> {
    *total += added;
    if *total > MAX_THINKING_BYTES {
        return Err(format!(
            "The model's reasoning ran past {} MiB, so the reply was cut off.",
            MAX_THINKING_BYTES / (1024 * 1024)
        ));
    }
    Ok(())
}

/// Logs what a reply cut off at the output limit had used, so a bug report
/// shows whether the model spent the budget on reasoning.
pub(super) fn log_cut_off(usage: Option<&Usage>, reasoning: Option<u64>) {
    if let Some(u) = usage {
        let split = reasoning.map(|r| format!(" ({r} reasoning)")).unwrap_or_default();
        crate::diagnostics::log!("ai", "Reply cut off at the output limit after {} input, {} output{split}", u.input, u.output);
    }
}

/// What a reply cut off at the output limit had spent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct CutOff {
    pub(super) output: u64,
    pub(super) reasoning: u64,
}

impl CutOff {
    /// Whether most of the output went on reasoning rather than the answer.
    fn mostly_reasoning(&self) -> bool {
        self.output > 0 && self.reasoning * 2 >= self.output
    }
}

/// Whether a reply cut off at the limit is worth one more try: only when
/// reasoning ate the output, nothing was retried yet, and the retry would
/// differ from the request that failed.
pub(super) fn should_retry_cut_off(cut: CutOff, retried: bool, request_can_change: bool) -> bool {
    !retried && request_can_change && cut.mostly_reasoning()
}

/// Reads Server-Sent Events, calling `f` with each event's data.
pub(super) fn read_sse(mut reader: impl BufRead, cancel: Option<&CancelToken>, mut f: impl FnMut(&str) -> Result<(), String>) -> Result<(), String> {
    let mut data = String::new();
    let mut line = Vec::new();
    loop {
        line.clear();
        let more = read_capped_line(&mut reader, &mut line, cancel)?;
        if cancel.is_some_and(CancelToken::is_cancelled) {
            return Err("Cancelled".into());
        }
        if !more {
            break;
        }
        let line = String::from_utf8_lossy(&line);
        if line.is_empty() {
            if !data.is_empty() {
                f(&data)?;
                data.clear();
            }
        } else if let Some(rest) = line.strip_prefix("data:") {
            if data.len() + rest.len() > MAX_LINE_BYTES {
                return Err(line_too_long());
            }
            if !data.is_empty() {
                data.push('\n');
            }
            data.push_str(rest.strip_prefix(' ').unwrap_or(rest));
        }
    }
    if !data.is_empty() {
        f(&data)?;
    }
    Ok(())
}

pub(super) fn anthropic_stream(
    reader: impl BufRead,
    price: Option<Price>,
    reply: Reply,
    cancel: Option<&CancelToken>,
    on: &mut dyn FnMut(Progress),
) -> Result<Merged, String> {
    let mut text = String::new();
    let mut thinking_total = 0;
    let mut stop_reason = None;
    let mut usage = Usage::default();
    let count = |u: &Value, field: &str| u[field].as_u64().unwrap_or(0);
    read_sse(reader, cancel, |data| {
        let event: Value = serde_json::from_str(data).map_err(|e| format!("Unreadable event from the Claude API: {e}"))?;
        match event["type"].as_str() {
            Some("message_start") => {
                let u = &event["message"]["usage"];
                usage.input = count(u, "input_tokens") + count(u, "cache_creation_input_tokens") + count(u, "cache_read_input_tokens");
                usage.output = count(u, "output_tokens");
                usage.cost = price.map(|p| p.cost(usage.input, usage.output));
            }
            Some("content_block_delta") => match event["delta"]["type"].as_str() {
                Some("thinking_delta") => {
                    let delta = event["delta"]["thinking"].as_str().unwrap_or_default();
                    count_thinking(&mut thinking_total, delta.len())?;
                    on(Progress::Thinking(delta.to_owned()));
                }
                Some("text_delta") => {
                    let delta = event["delta"]["text"].as_str().unwrap_or_default();
                    text.push_str(delta);
                    on(Progress::Output(delta.to_owned()));
                }
                _ => {}
            },
            Some("message_delta") => {
                stop_reason = event["delta"]["stop_reason"].as_str().map(str::to_owned);
                // Cumulative, so the last one is the total.
                if let Some(output) = event["usage"]["output_tokens"].as_u64() {
                    usage.output = output;
                    usage.cost = price.map(|p| p.cost(usage.input, usage.output));
                }
            }
            Some("error") => {
                return Err(format!(
                    "The Claude API reported an error: {}",
                    event["error"]["message"].as_str().unwrap_or("unknown")
                ));
            }
            _ => {}
        }
        Ok(())
    })?;
    match stop_reason.as_deref() {
        Some("refusal") => Err(t!("Claude declined to merge this object.")),
        Some("max_tokens") => {
            log_cut_off(Some(&usage), None);
            Err(t!("The merged result was too long and got cut off."))
        }
        _ => parse_reply(reply, &text).map(|m| Merged { usage: Some(usage), ..m }),
    }
}

pub(super) fn openai_body(model: &str, system: &str, prompt: &str, max_tokens: u64, reply: Reply, caps: Capabilities) -> Value {
    let mut body = json!({
        "model": model,
        "max_tokens": max_tokens,
        "messages": [{"role": "system", "content": system}, {"role": "user", "content": prompt}],
        "stream": true
    });
    if caps.stream_options {
        body["stream_options"] = json!({"include_usage": true});
    }
    if caps.structured_output {
        body["response_format"] = json!({"type": "json_schema", "json_schema": {"name": "merge", "strict": true, "schema": schema(reply)}});
    }
    if let Some(effort) = caps.reasoning {
        body["reasoning"] = json!({"effort": effort});
    }
    body
}

pub(super) fn downgrade_responses_caps(caps: &mut Capabilities, reply: &Value) -> bool {
    let msg = error_message(reply).to_ascii_lowercase();
    if msg.contains("max_output_tokens") && caps.max_output_tokens {
        caps.max_output_tokens = false;
        return true;
    }
    if msg.contains("store") && caps.store {
        caps.store = false;
        return true;
    }
    if msg.contains("reasoning") && caps.reasoning.is_some() {
        caps.reasoning = None;
        return true;
    }
    if (msg.contains("text.format") || msg.contains("json_schema") || msg.contains("text")) && caps.structured_output {
        caps.structured_output = false;
        return true;
    }
    if caps.structured_output || caps.max_output_tokens || caps.reasoning.is_some() {
        caps.structured_output = false;
        caps.max_output_tokens = false;
        caps.reasoning = None;
        return true;
    }
    if caps.store {
        caps.store = false;
        return true;
    }
    false
}

pub(super) fn responses_body(model: &str, system: &str, prompt: &str, max_tokens: u64, reply: Reply, caps: Capabilities) -> Value {
    let mut body = json!({
        "model": model,
        "instructions": system,
        "input": [{
            "type": "message",
            "role": "user",
            "content": [{"type": "input_text", "text": prompt}]
        }],
        "stream": true
    });
    if caps.max_output_tokens {
        body["max_output_tokens"] = json!(max_tokens);
    }
    if caps.store {
        body["store"] = json!(false);
    }
    if caps.structured_output {
        body["text"] = json!({
            "format": {
                "type": "json_schema",
                "name": "merge",
                "strict": true,
                "schema": schema(reply)
            }
        });
    }
    if let Some(effort) = caps.reasoning {
        body["reasoning"] = json!({"effort": effort});
    }
    body
}

type WireStreamFn = fn(Box<dyn BufRead>, Reply, Option<&CancelToken>, &mut dyn FnMut(Progress), &mut Option<CutOff>) -> Result<Merged, String>;

#[allow(clippy::too_many_arguments)]
fn merge_openai_wire(
    base_url: &str,
    endpoint: &str,
    model: &str,
    api_key: &str,
    system: &str,
    prompt: &str,
    max_tokens: u64,
    retry_tokens: u64,
    reply: Reply,
    cancel: Option<&CancelToken>,
    on: &mut dyn FnMut(Progress),
    build_body: fn(&str, &str, &str, u64, Reply, Capabilities) -> Value,
    downgrade: fn(&mut Capabilities, &Value) -> bool,
    stream: WireStreamFn,
    can_retry_cutoff: fn(Capabilities, u64, u64) -> bool,
) -> Result<Merged, String> {
    if model.trim().is_empty() {
        return Err(t!("Choose a model for the OpenAI-compatible provider in Preferences."));
    }
    validate_base_url(base_url)?;
    let url = format!("{}/{endpoint}", base_root(base_url));
    let mut caps = Capabilities::full(model);
    // Only OpenRouter documents `reasoning`; other servers get nothing, since
    // an unknown field is a hard error on some of them.
    caps.reasoning = is_openrouter(base_url).then_some(REASONING_EFFORT);
    let mut max_tokens = max_tokens;
    let mut retried = false;
    loop {
        let body = build_body(model, system, prompt, max_tokens, reply, caps);
        let mut response = with_backoff(cancel, on, || {
            let mut request = agent().post(&url).header("content-type", "application/json");
            if !api_key.is_empty() {
                request = request.header("authorization", &format!("Bearer {}", api_key.trim()));
            }
            request.send_json(&body).map_err(|e| format!("Could not reach {}: {e}", host(base_url)))
        })?;
        let status = response.status().as_u16();
        if status != 200 {
            let reply: Value = response.body_mut().read_json().unwrap_or(Value::Null);
            if is_unsupported_param_error(status, &reply) && downgrade(&mut caps, &reply) {
                continue;
            }
            return Err(http_error("The AI provider", status, &reply));
        }
        let mut cut = None;
        let result = stream(stream_reader(response.into_body(), cancel), reply, cancel, on, &mut cut);
        let Some(cut) = cut else {
            return result;
        };
        let can_change = can_retry_cutoff(caps, max_tokens, retry_tokens);
        if should_retry_cut_off(cut, retried, can_change) {
            retried = true;
            max_tokens = max_tokens.max(retry_tokens);
            if caps.reasoning.is_some() {
                caps.reasoning = Some(RETRY_REASONING_EFFORT);
            }
            on(Progress::Thinking(
                "\nThe model spent its output limit reasoning; trying once more with less reasoning.\n".into(),
            ));
            continue;
        }
        return Err(if cut.mostly_reasoning() {
            t!("The merged result was too long and got cut off while the model was still reasoning.")
        } else {
            t!("The merged result was too long and got cut off.")
        });
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn merge_openai(
    base_url: &str,
    model: &str,
    api_key: &str,
    system: &str,
    prompt: &str,
    max_tokens: u64,
    retry_tokens: u64,
    reply: Reply,
    cancel: Option<&CancelToken>,
    on: &mut dyn FnMut(Progress),
) -> Result<Merged, String> {
    merge_openai_wire(
        base_url,
        "chat/completions",
        model,
        api_key,
        system,
        prompt,
        max_tokens,
        retry_tokens,
        reply,
        cancel,
        on,
        openai_body,
        |caps, _| {
            if caps.structured_output || caps.stream_options || caps.reasoning.is_some() {
                *caps = Capabilities::minimal();
                true
            } else {
                false
            }
        },
        openai_stream_counted,
        |caps, max_tokens, retry_tokens| caps.reasoning.is_some() || retry_tokens > max_tokens,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn merge_responses(
    base_url: &str,
    model: &str,
    api_key: &str,
    system: &str,
    prompt: &str,
    max_tokens: u64,
    retry_tokens: u64,
    reply: Reply,
    cancel: Option<&CancelToken>,
    on: &mut dyn FnMut(Progress),
) -> Result<Merged, String> {
    merge_openai_wire(
        base_url,
        "responses",
        model,
        api_key,
        system,
        prompt,
        max_tokens,
        retry_tokens,
        reply,
        cancel,
        on,
        responses_body,
        downgrade_responses_caps,
        responses_stream_counted,
        |caps, max_tokens, retry_tokens| caps.reasoning.is_some() || (caps.max_output_tokens && retry_tokens > max_tokens),
    )
}

/// Splits a reply into reasoning and answer when the model writes its
/// reasoning inline as `<think>…</think>`, as many local models do. While
/// the opening tag may still be arriving, nothing counts as answer yet.
pub(super) fn split_think(raw: &str) -> (&str, &str) {
    let trimmed = raw.trim_start();
    if let Some(rest) = trimmed.strip_prefix("<think>") {
        return match rest.split_once("</think>") {
            Some((thinking, answer)) => (thinking, answer),
            None => (rest, ""),
        };
    }
    if "<think>".starts_with(trimmed) { ("", "") } else { ("", raw) }
}

#[cfg(test)]
pub(super) fn openai_stream(reader: impl BufRead, reply: Reply, cancel: Option<&CancelToken>, on: &mut dyn FnMut(Progress)) -> Result<Merged, String> {
    openai_stream_counted(reader, reply, cancel, on, &mut None)
}

/// Like [`openai_stream`], and when the reply is cut off at the output limit
/// sets `cut` to what it had spent.
pub(super) fn openai_stream_counted(
    mut reader: impl BufRead,
    reply: Reply,
    cancel: Option<&CancelToken>,
    on: &mut dyn FnMut(Progress),
    cut: &mut Option<CutOff>,
) -> Result<Merged, String> {
    // Some servers ignore `stream` and send a single JSON reply.
    let first = reader
        .fill_buf()
        .map_err(|e| read_error(&e, cancel))?
        .iter()
        .copied()
        .find(|b| !b.is_ascii_whitespace());
    if first == Some(b'{') {
        let mut body = String::new();
        reader.read_to_string(&mut body).map_err(|e| read_error(&e, cancel))?;
        let reply: Value = serde_json::from_str(&body).map_err(|e| format!("Unreadable reply from the AI provider: {e}"))?;
        let message = &reply["choices"][0]["message"];
        if let Some(reasoning) = message["reasoning"].as_str().or(message["reasoning_content"].as_str()) {
            on(Progress::Thinking(reasoning.to_owned()));
        }
        return parse_openai(200, &reply);
    }

    let (mut raw, mut thinking_sent, mut answer_sent) = (String::new(), 0, 0);
    let mut thinking_total = 0;
    let mut finish = None;
    let mut usage = None;
    let mut reported_reasoning = None;
    read_sse(reader, cancel, |data| {
        if data.trim() == "[DONE]" {
            return Ok(());
        }
        let chunk: Value = serde_json::from_str(data).map_err(|e| format!("Unreadable event from the AI provider: {e}"))?;
        if let Some(message) = chunk.pointer("/error/message").and_then(Value::as_str) {
            return Err(format!("The AI provider reported an error: {message}"));
        }
        if chunk["usage"].is_object() {
            usage = openai_usage(&chunk["usage"]);
            reported_reasoning = reasoning_tokens(&chunk["usage"]);
        }
        let choice = &chunk["choices"][0];
        if let Some(reason) = choice["finish_reason"].as_str() {
            finish = Some(reason.to_owned());
        }
        let delta = &choice["delta"];
        // OpenRouter sends `reasoning`; DeepSeek-style servers `reasoning_content`.
        if let Some(reasoning) = delta["reasoning"].as_str().or(delta["reasoning_content"].as_str()).filter(|r| !r.is_empty()) {
            count_thinking(&mut thinking_total, reasoning.len())?;
            on(Progress::Thinking(reasoning.to_owned()));
        }
        if let Some(content) = delta["content"].as_str() {
            raw.push_str(content);
            let (thinking, answer) = split_think(&raw);
            if thinking.len() > thinking_sent {
                count_thinking(&mut thinking_total, thinking.len() - thinking_sent)?;
                on(Progress::Thinking(thinking[thinking_sent..].to_owned()));
                thinking_sent = thinking.len();
            }
            if answer.len() > answer_sent {
                on(Progress::Output(answer[answer_sent..].to_owned()));
                answer_sent = answer.len();
            }
        }
        Ok(())
    })?;
    match finish.as_deref() {
        Some("length") => {
            let answer = split_think(&raw).1.len();
            // About four bytes a token when the provider doesn't count them.
            let estimate = |bytes: usize| (bytes as u64).div_ceil(4);
            let spent = CutOff {
                output: usage.as_ref().map_or(estimate(thinking_total + answer), |u| u.output),
                reasoning: reported_reasoning.unwrap_or(estimate(thinking_total)),
            };
            log_cut_off(usage.as_ref(), Some(spent.reasoning));
            *cut = Some(spent);
            Err(t!("The merged result was too long and got cut off."))
        }
        Some("content_filter") => Err(t!("The model declined to merge this object.")),
        _ => parse_reply(reply, split_think(&raw).1).map(|m| Merged { usage, ..m }),
    }
}

/// The reasoning tokens a provider counted inside the completion, when it says.
pub(super) fn reasoning_tokens(u: &Value) -> Option<u64> {
    u.pointer("/completion_tokens_details/reasoning_tokens").and_then(Value::as_u64)
}

pub(super) fn openai_usage(u: &Value) -> Option<Usage> {
    Some(Usage {
        input: u["prompt_tokens"].as_u64()?,
        output: u["completion_tokens"].as_u64().unwrap_or(0),
        cost: u["cost"].as_f64(),
    })
}

pub(super) fn responses_usage(u: &Value) -> Option<Usage> {
    Some(Usage {
        input: u["input_tokens"].as_u64().or_else(|| u["prompt_tokens"].as_u64())?,
        output: u["output_tokens"].as_u64().or_else(|| u["completion_tokens"].as_u64()).unwrap_or(0),
        cost: u["cost"].as_f64(),
    })
}

pub(super) fn responses_reasoning_tokens(u: &Value) -> Option<u64> {
    u.pointer("/output_tokens_details/reasoning_tokens")
        .or_else(|| u.pointer("/completion_tokens_details/reasoning_tokens"))
        .and_then(Value::as_u64)
}

#[derive(Default)]
struct ResponsesOutput {
    text: String,
    reasoning: String,
    refusal: String,
}

fn append_reasoning_parts(out: &mut String, parts: &Value) {
    if let Some(arr) = parts.as_array() {
        for part in arr {
            if let Some(text) = part["text"].as_str() {
                out.push_str(text);
            }
        }
    } else if let Some(s) = parts.as_str() {
        out.push_str(s);
    }
}

fn extract_responses_output(resp: &Value) -> ResponsesOutput {
    let mut out = ResponsesOutput::default();
    if let Some(items) = resp["output"].as_array() {
        for item in items {
            if item["type"].as_str() == Some("reasoning") {
                let before = out.reasoning.len();
                append_reasoning_parts(&mut out.reasoning, &item["summary"]);
                if out.reasoning.len() == before {
                    append_reasoning_parts(&mut out.reasoning, &item["content"]);
                }
                continue;
            }
            if let Some(parts) = item["content"].as_array() {
                for part in parts {
                    match part["type"].as_str() {
                        Some("refusal") => {
                            if let Some(r) = part["refusal"].as_str().or_else(|| part["text"].as_str()) {
                                out.refusal.push_str(r);
                            }
                        }
                        Some("output_text" | "text") | None => {
                            if let Some(t) = part["text"].as_str() {
                                out.text.push_str(t);
                            }
                        }
                        _ => {}
                    }
                }
            } else if let Some(s) = item["content"].as_str() {
                out.text.push_str(s);
            }
        }
    }
    if out.text.is_empty()
        && let Some(t) = resp["output_text"].as_str()
    {
        out.text.push_str(t);
    }
    out
}

fn responses_error_text(val: &Value) -> &str {
    let msg = error_message(val);
    if msg.is_empty() { "unknown" } else { msg }
}

#[allow(clippy::too_many_arguments)]
fn finish_responses_reply(
    reply: Reply,
    status: Option<&str>,
    incomplete_reason: Option<&str>,
    raw: &str,
    thinking_bytes: usize,
    refusal: &str,
    usage: Option<Usage>,
    reported_reasoning: Option<u64>,
    cut: &mut Option<CutOff>,
) -> Result<Merged, String> {
    match status {
        Some("incomplete") => match incomplete_reason {
            Some("content_filter") => return Err(t!("The model declined to merge this object.")),
            Some("max_output_tokens") | None => {
                let answer = split_think(raw).1.len();
                // About four bytes a token when the provider doesn't count them.
                let estimate = |bytes: usize| (bytes as u64).div_ceil(4);
                let spent = CutOff {
                    output: usage.as_ref().map_or(estimate(thinking_bytes + answer), |u| u.output),
                    reasoning: reported_reasoning.unwrap_or(estimate(thinking_bytes)),
                };
                log_cut_off(usage.as_ref(), Some(spent.reasoning));
                *cut = Some(spent);
                return Err(t!("The merged result was too long and got cut off."));
            }
            Some(other) => return Err(format!("The AI provider stopped early ({other}).")),
        },
        Some("failed") => return Err("The AI provider reported an error: unknown".into()),
        _ => {}
    }
    if !refusal.is_empty() {
        return Err(format!("The model declined to merge this object: {refusal}"));
    }
    if raw.is_empty() {
        return Err("The AI provider sent an empty reply.".into());
    }
    parse_reply(reply, split_think(raw).1).map(|m| Merged { usage, ..m })
}

fn parse_responses_object(reply_kind: Reply, resp: &Value, on: &mut dyn FnMut(Progress), cut: &mut Option<CutOff>) -> Result<Merged, String> {
    if !resp["error"].is_null() {
        return Err(format!("The AI provider reported an error: {}", responses_error_text(resp)));
    }
    let out = extract_responses_output(resp);
    let usage = responses_usage(&resp["usage"]);
    let reported_reasoning = responses_reasoning_tokens(&resp["usage"]);
    if !out.reasoning.is_empty() {
        on(Progress::Thinking(out.reasoning.clone()));
    }
    let (inline_thinking, _) = split_think(&out.text);
    if out.reasoning.is_empty() && !inline_thinking.is_empty() {
        on(Progress::Thinking(inline_thinking.to_owned()));
    }
    let status = resp["status"].as_str();
    if status == Some("failed") {
        return Err(format!("The AI provider reported an error: {}", responses_error_text(resp)));
    }
    let thinking_bytes = if !out.reasoning.is_empty() {
        out.reasoning.len()
    } else {
        inline_thinking.len()
    };
    finish_responses_reply(
        reply_kind,
        status,
        resp.pointer("/incomplete_details/reason").and_then(Value::as_str),
        &out.text,
        thinking_bytes,
        &out.refusal,
        usage,
        reported_reasoning,
        cut,
    )
}

#[derive(Default)]
struct ResponsesStreamState {
    raw: String,
    thinking_sent: usize,
    answer_sent: usize,
    thinking_total: usize,
    saw_text_delta: bool,
    saw_refusal_delta: bool,
    refusal: String,
    status: Option<String>,
    incomplete_reason: Option<String>,
    usage: Option<Usage>,
    reported_reasoning: Option<u64>,
}

impl ResponsesStreamState {
    fn push_thinking(&mut self, delta: &str, on: &mut dyn FnMut(Progress)) -> Result<(), String> {
        if delta.is_empty() {
            return Ok(());
        }
        count_thinking(&mut self.thinking_total, delta.len())?;
        on(Progress::Thinking(delta.to_owned()));
        Ok(())
    }

    fn push_output(&mut self, chunk: &str, on: &mut dyn FnMut(Progress)) -> Result<(), String> {
        if chunk.is_empty() {
            return Ok(());
        }
        self.raw.push_str(chunk);
        let (thinking, answer) = split_think(&self.raw);
        if thinking.len() > self.thinking_sent {
            count_thinking(&mut self.thinking_total, thinking.len() - self.thinking_sent)?;
            on(Progress::Thinking(thinking[self.thinking_sent..].to_owned()));
            self.thinking_sent = thinking.len();
        }
        if answer.len() > self.answer_sent {
            on(Progress::Output(answer[self.answer_sent..].to_owned()));
            self.answer_sent = answer.len();
        }
        Ok(())
    }
}

#[cfg(test)]
pub(super) fn responses_stream(reader: impl BufRead, reply: Reply, cancel: Option<&CancelToken>, on: &mut dyn FnMut(Progress)) -> Result<Merged, String> {
    responses_stream_counted(reader, reply, cancel, on, &mut None)
}

pub(super) fn responses_stream_counted(
    mut reader: impl BufRead,
    reply: Reply,
    cancel: Option<&CancelToken>,
    on: &mut dyn FnMut(Progress),
    cut: &mut Option<CutOff>,
) -> Result<Merged, String> {
    let first = reader
        .fill_buf()
        .map_err(|e| read_error(&e, cancel))?
        .iter()
        .copied()
        .find(|b| !b.is_ascii_whitespace());
    if first == Some(b'{') {
        let mut body = String::new();
        reader.read_to_string(&mut body).map_err(|e| read_error(&e, cancel))?;
        let resp: Value = serde_json::from_str(&body).map_err(|e| format!("Unreadable reply from the AI provider: {e}"))?;
        return parse_responses_object(reply, &resp, on, cut);
    }

    let mut state = ResponsesStreamState::default();
    read_sse(reader, cancel, |data| {
        if data.trim() == "[DONE]" {
            return Ok(());
        }
        let event: Value = serde_json::from_str(data).map_err(|e| format!("Unreadable event from the AI provider: {e}"))?;
        let event_type = event["type"].as_str();
        match event_type {
            Some("response.output_text.delta") => {
                if let Some(delta) = event["delta"].as_str().filter(|d| !d.is_empty()) {
                    state.saw_text_delta = true;
                    state.push_output(delta, on)?;
                }
            }
            Some("response.output_text.done") => {
                if !state.saw_text_delta
                    && let Some(text) = event["text"].as_str().filter(|t| !t.is_empty())
                {
                    state.push_output(text, on)?;
                }
            }
            Some("response.reasoning_summary_text.delta" | "response.reasoning_text.delta" | "response.reasoning.delta") => {
                if let Some(delta) = event["delta"].as_str().filter(|d| !d.is_empty()) {
                    state.push_thinking(delta, on)?;
                }
            }
            Some("response.refusal.delta") => {
                if let Some(delta) = event["delta"].as_str() {
                    state.saw_refusal_delta = true;
                    state.refusal.push_str(delta);
                }
            }
            Some("response.refusal.done") => {
                if !state.saw_refusal_delta
                    && let Some(r) = event["refusal"].as_str()
                {
                    state.refusal.push_str(r);
                }
            }
            Some("response.completed" | "response.incomplete") => {
                let resp = &event["response"];
                if !resp["error"].is_null() || resp["status"].as_str() == Some("failed") {
                    return Err(format!("The AI provider reported an error: {}", responses_error_text(resp)));
                }
                if resp["usage"].is_object() {
                    state.usage = responses_usage(&resp["usage"]);
                    state.reported_reasoning = responses_reasoning_tokens(&resp["usage"]);
                }
                let default_status = (event_type == Some("response.incomplete")).then_some("incomplete");
                if let Some(s) = resp["status"].as_str().or(default_status) {
                    state.status = Some(s.to_owned());
                }
                if let Some(r) = resp.pointer("/incomplete_details/reason").and_then(Value::as_str) {
                    state.incomplete_reason = Some(r.to_owned());
                }
                if state.raw.is_empty() || state.refusal.is_empty() || state.thinking_total == 0 {
                    let out = extract_responses_output(resp);
                    if state.thinking_total == 0 && !out.reasoning.is_empty() {
                        state.push_thinking(&out.reasoning, on)?;
                    }
                    if state.raw.is_empty() && !out.text.is_empty() {
                        state.push_output(&out.text, on)?;
                    }
                    if state.refusal.is_empty() && !out.refusal.is_empty() {
                        state.refusal = out.refusal;
                    }
                }
            }
            Some("response.failed") => {
                let mut msg = error_message(&event["response"]);
                if msg.is_empty() {
                    msg = error_message(&event);
                }
                let msg = if msg.is_empty() { "unknown" } else { msg };
                return Err(format!("The AI provider reported an error: {msg}"));
            }
            Some("error") => {
                return Err(format!("The AI provider reported an error: {}", responses_error_text(&event)));
            }
            _ => {
                if let Some(msg) = event.pointer("/error/message").and_then(Value::as_str) {
                    return Err(format!("The AI provider reported an error: {msg}"));
                }
            }
        }
        Ok(())
    })?;
    finish_responses_reply(
        reply,
        state.status.as_deref(),
        state.incomplete_reason.as_deref(),
        &state.raw,
        state.thinking_total,
        &state.refusal,
        state.usage,
        state.reported_reasoning,
        cut,
    )
}

pub(super) fn http_error(service: &str, status: u16, reply: &Value) -> String {
    // OpenAI-style servers sometimes put a bare string in `error`.
    let msg = error_message(reply);
    let message = if msg.is_empty() { "unknown error" } else { msg };
    match status {
        401 | 403 => format!("{service} rejected the API key ({message})"),
        429 => format!("Rate limited by {service}, try again shortly ({message})"),
        _ => format!("{service} error {status}: {message}"),
    }
}

pub(super) fn parse_openai(status: u16, reply: &Value) -> Result<Merged, String> {
    if status != 200 {
        return Err(http_error("The AI provider", status, reply));
    }
    let choice = &reply["choices"][0];
    match choice["finish_reason"].as_str() {
        Some("length") => {
            let usage = openai_usage(&reply["usage"]);
            log_cut_off(usage.as_ref(), reasoning_tokens(&reply["usage"]));
            return Err(t!("The merged result was too long and got cut off."));
        }
        Some("content_filter") => return Err(t!("The model declined to merge this object.")),
        _ => {}
    }
    if let Some(refusal) = choice.pointer("/message/refusal").and_then(Value::as_str) {
        return Err(format!("The model declined to merge this object: {refusal}"));
    }
    let text = choice
        .pointer("/message/content")
        .and_then(Value::as_str)
        .ok_or("The AI provider sent an empty reply.")?;
    parse_merged(text).map(|m| Merged {
        usage: openai_usage(&reply["usage"]),
        ..m
    })
}

/// Reads the model's answer as `reply` says. A repair answer is kept as its
/// raw JSON in `script` for [`decide_fix`] to read.
pub(super) fn parse_reply(reply: Reply, text: &str) -> Result<Merged, String> {
    match reply {
        Reply::Merge => parse_merged(text),
        Reply::Fix => {
            parse_fix_reply(text)?;
            Ok(Merged {
                script: text.to_owned(),
                notes: String::new(),
                usage: None,
            })
        }
    }
}

/// Reads the `{script, notes}` object, tolerating the code fences and
/// surrounding chatter that models without structured output tend to add.
pub(super) fn parse_merged(text: &str) -> Result<Merged, String> {
    if let Ok(merged) = serde_json::from_str(text.trim()) {
        return Ok(merged);
    }
    let (Some(start), Some(end)) = (text.find('{'), text.rfind('}')) else {
        return Err(t!("The model's reply did not contain the merged result."));
    };
    serde_json::from_str(&text[start..=end]).map_err(|e| format!("The model's reply was not in the expected format: {e}"))
}
