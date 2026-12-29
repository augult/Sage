//! What kind of failure a provider's error answer is.
//!
//! A status says little by itself: 429 is a busy model, a limit per minute, a limit per day or an
//! empty account, depending on who sends it. So the codes each vendor documents in the body are
//! read first, then the words where a vendor gives no code, and the status last. The codes are
//! those in the vendors' error references as of 29 December 2026.

use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    /// The model has no capacity left right now, whoever asks.
    Busy,
    /// The account asks faster than it may; it passes within minutes.
    RateLimit,
    /// The account used up what it gets for the day.
    DailyLimit,
    /// The account has no money left.
    Credit,
    /// A limit on spending was reached, set by the account's owner or by the provider.
    SpendLimit,
    Key,
    /// The key is good, but not for this.
    Denied,
    /// The provider does not serve the user's country.
    Region,
    /// A content filter refused the request.
    Filtered,
    /// The conversation does not fit the model or the server.
    TooLong,
    Model,
    Timeout,
    Server,
    /// The provider understood the request to be wrong.
    Rejected,
    /// The status is all there is to say.
    Other,
}

const LABELS: &[(Fault, &str)] = &[
    (Fault::Busy, "model busy"),
    (Fault::RateLimit, "rate limit"),
    (Fault::DailyLimit, "daily limit"),
    (Fault::Credit, "no credit"),
    (Fault::SpendLimit, "spending limit"),
    (Fault::Key, "API key"),
    (Fault::Denied, "no access"),
    (Fault::Region, "region"),
    (Fault::Filtered, "content filter"),
    (Fault::TooLong, "too long"),
    (Fault::Model, "model not available"),
    (Fault::Timeout, "timeout"),
    (Fault::Server, "server error"),
    (Fault::Rejected, "request rejected"),
];

/// Codes in the body, over all vendors: no two of them use one code for different things.
const CODES: &[(&str, Fault)] = &[
    // OpenRouter: what `error.metadata` says about itself. Paid requests still running hold back
    // the next one, for a moment only, although the status is 402.
    ("openrouter_in_flight_budget", Fault::RateLimit),
    ("openrouter_new_account", Fault::RateLimit),
    ("openrouter_guardrail_rate_limit", Fault::RateLimit),
    ("openrouter_credits", Fault::Credit),
    ("openrouter_key_limit", Fault::SpendLimit),
    ("openrouter_guardrail_budget", Fault::SpendLimit),
    ("openrouter_workspace_budget", Fault::SpendLimit),
    ("token_limit_exceeded", Fault::SpendLimit),
    ("provider_overloaded", Fault::Busy),
    ("content_policy_violation", Fault::Filtered),
    ("refusal", Fault::Filtered),
    ("string_too_long", Fault::TooLong),
    ("payload_too_large", Fault::TooLong),
    ("payment_required", Fault::Credit),
    ("authentication", Fault::Key),
    // OpenAI. The broad `insufficient_quota` can stand beside any of the narrow ones.
    ("organization_spend_limit_exceeded", Fault::SpendLimit),
    ("project_spend_limit_exceeded", Fault::SpendLimit),
    ("api_key_spend_limit_exceeded", Fault::SpendLimit),
    ("organization_usage_limit_exceeded", Fault::SpendLimit),
    ("credit_balance_exhausted", Fault::Credit),
    ("insufficient_quota", Fault::Credit),
    ("server_is_overloaded", Fault::Busy),
    ("slow_down", Fault::RateLimit),
    ("model_not_found", Fault::Model),
    ("context_length_exceeded", Fault::TooLong),
    ("invalid_api_key", Fault::Key),
    ("unsupported_country_region_territory", Fault::Region),
    // Anthropic. Its spending cap comes as a `rate_limit_error` with this beside it.
    ("enforced_spend_limit_reached", Fault::SpendLimit),
    ("billing_error", Fault::Credit),
    ("overloaded_error", Fault::Busy),
    ("request_too_large", Fault::TooLong),
    ("authentication_error", Fault::Key),
    ("timeout_error", Fault::Timeout),
    // Google.
    ("api_key_invalid", Fault::Key),
    // Moonshot.
    ("engine_overloaded_error", Fault::Busy),
    ("exceeded_current_quota_error", Fault::Credit),
    ("invalid_authentication_error", Fault::Key),
    ("incorrect_api_key_error", Fault::Key),
    ("resource_not_found_error", Fault::Model),
    ("content_filter", Fault::Filtered),
];

/// Words, with the statuses they count for, where a vendor sends no code of its own.
const WORDS: &[(&[u16], &str, Fault)] = &[
    (&[400, 401, 403, 429], "usage limits", Fault::SpendLimit),
    (&[400, 403, 429], "credit balance is too low", Fault::Credit),
    (&[403, 429], "used all available credits", Fault::Credit),
    (&[403, 429], "insufficient balance", Fault::Credit),
    (&[400], "incorrect api key", Fault::Key),
    (&[400], "api key not valid", Fault::Key),
    (&[400], "invalid api key", Fault::Key),
    (&[403], "reported as leaked", Fault::Key),
    (&[400, 403], "location is not supported", Fault::Region),
    (&[400, 403], "not available in your country", Fault::Region),
    (&[403], "country, region, or territory", Fault::Region),
    (&[400, 422], "context length", Fault::TooLong),
    (&[400, 422], "context window", Fault::TooLong),
    (&[400, 422], "maximum context", Fault::TooLong),
    (&[400, 422], "model token limit", Fault::TooLong),
    (&[400, 422], "token length too long", Fault::TooLong),
    (&[400, 422], "prompt is too long", Fault::TooLong),
    (&[404], "model", Fault::Model),
    (&[404], "no endpoints", Fault::Model),
    (&[429], "overloaded", Fault::Busy),
    (&[429], "upstream", Fault::Busy),
    (&[429], "per day", Fault::DailyLimit),
    (&[429], "per-day", Fault::DailyLimit),
    (&[429], "perday", Fault::DailyLimit),
    (&[429], "per_day", Fault::DailyLimit),
    (&[429], "tpd", Fault::DailyLimit),
    (&[429], "rpd", Fault::DailyLimit),
];

/// What OpenRouter says when it is the provider behind it that failed.
const RELAYED: &str = "Provider returned error";

impl Fault {
    /// Two or three words for it, as they stand in the text of the error.
    pub fn label(self) -> &'static str {
        LABELS
            .iter()
            .find(|(fault, _)| *fault == self)
            .map_or("", |(_, label)| label)
    }

    /// Reads back the text of `ProviderError::Http`: the status, the fault and what was said.
    /// Sessions from before faults were told apart have none in it; the words still tell.
    pub fn in_text(error: &str) -> Option<(u16, Fault, &str)> {
        let rest = error.strip_prefix("provider returned HTTP ")?;
        let digits = rest.find(|c: char| !c.is_ascii_digit())?;
        let status = rest[..digits].parse().ok()?;
        let rest = &rest[digits..];
        for (fault, label) in LABELS {
            if let Some(said) = rest
                .strip_prefix(" (")
                .and_then(|r| r.strip_prefix(label))
                .and_then(|r| r.strip_prefix("):"))
            {
                return Some((status, *fault, said.trim()));
            }
        }
        let said = rest.strip_prefix(':')?.trim();
        Some((status, Fault::of(status, &[], said), said))
    }

    /// Whether the same request can go through a little later.
    pub fn passes(self) -> bool {
        matches!(
            self,
            Fault::Busy | Fault::RateLimit | Fault::Timeout | Fault::Server
        )
    }

    fn of(status: u16, codes: &[String], said: &str) -> Fault {
        let coded = CODES
            .iter()
            .find(|(code, _)| codes.iter().any(|c| c == code));
        if let Some((_, fault)) = coded {
            return *fault;
        }
        let mut text = said.to_lowercase();
        for code in codes {
            text.push(' ');
            text.push_str(code);
        }
        let worded = WORDS
            .iter()
            .find(|(on, words, _)| on.contains(&status) && text.contains(words));
        if let Some((.., fault)) = worded {
            return *fault;
        }
        match status {
            400 | 422 => Fault::Rejected,
            401 => Fault::Key,
            402 => Fault::Credit,
            403 => Fault::Denied,
            408 | 504 | 524 => Fault::Timeout,
            413 => Fault::TooLong,
            429 => Fault::RateLimit,
            // 498 is Groq's "no capacity", 529 is Anthropic's and Together's.
            498 | 503 | 529 => Fault::Busy,
            500..=599 => Fault::Server,
            _ => Fault::Other,
        }
    }
}

/// The fault in an error body, and the message in it that says most.
pub(super) fn read(status: u16, body: &str) -> (Fault, String) {
    let Ok(v) = serde_json::from_str::<Value>(body) else {
        return (Fault::of(status, &[], body), short(body));
    };
    read_json(status, &v)
}

pub(super) fn read_json(status: u16, v: &Value) -> (Fault, String) {
    // Google wraps the object in a list.
    let v = v.get(0).unwrap_or(v);
    let error = v.get("error").unwrap_or(v);
    let at = |path: &str| error.pointer(path).filter(|x| !x.is_null());

    let mut codes: Vec<String> = Vec::new();
    let mut add = |code: Option<&Value>| {
        if let Some(code) = code.and_then(Value::as_str) {
            codes.push(code.to_lowercase());
        }
    };
    add(v.get("code"));
    for path in [
        "/code",
        "/type",
        "/status",
        "/details/error_code",
        "/metadata/limit_source",
        "/metadata/error_type",
        "/metadata/provider_code",
    ] {
        add(at(path));
    }
    for detail in at("/details")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        add(detail.get("reason"));
        let violations = detail.get("violations").and_then(Value::as_array);
        for violation in violations.into_iter().flatten() {
            add(violation.get("quotaId"));
        }
    }

    let said = error
        .get("message")
        .and_then(Value::as_str)
        .or_else(|| error.as_str());
    let behind = at("/metadata/raw").map(behind);
    // OpenRouter passes a full provider on as a 429 of its own. With the user's own key at that
    // provider it is their limit there; otherwise it is everybody's, and the model is what is busy.
    let relayed = at("/metadata/provider_name").is_some() || said == Some(RELAYED);
    let own_key = at("/metadata/is_byok").and_then(Value::as_bool) == Some(true);
    let mut fault = Fault::of(
        status,
        &codes,
        &format!("{} {}", said.unwrap_or(""), behind.as_deref().unwrap_or("")),
    );
    if status == 429 && relayed {
        match fault {
            Fault::RateLimit | Fault::DailyLimit if !own_key => fault = Fault::Busy,
            Fault::Busy if own_key => fault = Fault::RateLimit,
            _ => {}
        }
    }

    let said = match (said, behind) {
        (None | Some(RELAYED), Some(behind)) if !behind.is_empty() => behind,
        (Some(said), _) => said.to_owned(),
        (None, _) => v.to_string(),
    };
    (fault, short(&said))
}

/// What the provider behind OpenRouter said: plain text, or an error body of its own.
fn behind(raw: &Value) -> String {
    let parsed = raw.as_str().and_then(|s| serde_json::from_str(s).ok());
    let v = parsed.as_ref().unwrap_or(raw);
    let v = v.get(0).unwrap_or(v);
    ["/error/message", "/message", "/error", "/detail"]
        .iter()
        .find_map(|path| v.pointer(path)?.as_str())
        .or_else(|| raw.as_str())
        .unwrap_or("")
        .to_owned()
}

fn short(said: &str) -> String {
    crate::util::truncate_chars(said.trim(), 400)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One answer per documented case, in the shape its vendor sends.
    #[test]
    fn every_vendor_is_understood_in_its_own_words() {
        for (vendor, status, body, fault) in [
            // OpenRouter
            (
                "openrouter",
                429,
                r#"{"error":{"code":429,"message":"Provider returned error","metadata":{"provider_name":"Venice","raw":"x/y:free is temporarily rate-limited upstream."}}}"#,
                Fault::Busy,
            ),
            (
                "openrouter",
                429,
                r#"{"error":{"code":429,"message":"Provider returned error"}}"#,
                Fault::Busy,
            ),
            (
                "openrouter",
                429,
                r#"{"error":{"code":429,"message":"Provider returned error","metadata":{"provider_name":"Groq","is_byok":true,"raw":"rate-limited upstream"}}}"#,
                Fault::RateLimit,
            ),
            (
                "openrouter",
                429,
                r#"{"error":{"code":429,"message":"Rate limit exceeded: free-models-per-day"}}"#,
                Fault::DailyLimit,
            ),
            (
                "openrouter",
                429,
                r#"{"error":{"code":429,"message":"Rate limit exceeded: free-models-per-min"}}"#,
                Fault::RateLimit,
            ),
            (
                "openrouter",
                429,
                r#"{"error":{"code":429,"message":"Rate limit exceeded","metadata":{"error_type":"rate_limit_exceeded"}}}"#,
                Fault::RateLimit,
            ),
            (
                "openrouter",
                402,
                r#"{"error":{"code":402,"message":"x","metadata":{"limit_source":"openrouter_in_flight_budget"}}}"#,
                Fault::RateLimit,
            ),
            (
                "openrouter",
                402,
                r#"{"error":{"code":402,"message":"x","metadata":{"limit_source":"openrouter_credits"}}}"#,
                Fault::Credit,
            ),
            (
                "openrouter",
                403,
                r#"{"error":{"code":403,"message":"x","metadata":{"limit_source":"openrouter_key_limit"}}}"#,
                Fault::SpendLimit,
            ),
            (
                "openrouter",
                403,
                r#"{"error":{"code":403,"message":"x","metadata":{"error_type":"content_policy_violation","provider_name":"a"}}}"#,
                Fault::Filtered,
            ),
            (
                "openrouter",
                503,
                r#"{"error":{"code":503,"message":"x","metadata":{"error_type":"provider_overloaded"}}}"#,
                Fault::Busy,
            ),
            (
                "openrouter",
                502,
                r#"{"error":{"code":502,"message":"x","metadata":{"error_type":"provider_unavailable"}}}"#,
                Fault::Server,
            ),
            (
                "openrouter",
                404,
                r#"{"error":{"code":404,"message":"No endpoints found that support tool use."}}"#,
                Fault::Model,
            ),
            // OpenAI
            (
                "openai",
                429,
                r#"{"error":{"message":"x","type":"insufficient_quota","code":"credit_balance_exhausted"}}"#,
                Fault::Credit,
            ),
            (
                "openai",
                429,
                r#"{"error":{"message":"x","type":"insufficient_quota","code":"project_spend_limit_exceeded"}}"#,
                Fault::SpendLimit,
            ),
            (
                "openai",
                429,
                r#"{"error":{"message":"x","type":"rate_limit_error","code":"slow_down"}}"#,
                Fault::RateLimit,
            ),
            (
                "openai",
                503,
                r#"{"error":{"message":"x","type":"service_unavailable_error","code":"server_is_overloaded"}}"#,
                Fault::Busy,
            ),
            (
                "openai",
                404,
                r#"{"error":{"message":"x","code":"model_not_found"}}"#,
                Fault::Model,
            ),
            (
                "openai",
                401,
                r#"{"error":{"message":"Incorrect API key provided"}}"#,
                Fault::Key,
            ),
            (
                "openai",
                403,
                r#"{"error":{"message":"Country, region, or territory not supported"}}"#,
                Fault::Region,
            ),
            // Anthropic
            (
                "anthropic",
                529,
                r#"{"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}"#,
                Fault::Busy,
            ),
            (
                "anthropic",
                429,
                r#"{"type":"error","error":{"type":"rate_limit_error","message":"x"}}"#,
                Fault::RateLimit,
            ),
            (
                "anthropic",
                429,
                r#"{"type":"error","error":{"type":"rate_limit_error","message":"x","details":{"error_code":"enforced_spend_limit_reached"}}}"#,
                Fault::SpendLimit,
            ),
            (
                "anthropic",
                400,
                r#"{"type":"error","error":{"type":"invalid_request_error","message":"You have reached your specified API usage limits."}}"#,
                Fault::SpendLimit,
            ),
            (
                "anthropic",
                402,
                r#"{"type":"error","error":{"type":"billing_error","message":"x"}}"#,
                Fault::Credit,
            ),
            (
                "anthropic",
                413,
                r#"{"type":"error","error":{"type":"request_too_large","message":"x"}}"#,
                Fault::TooLong,
            ),
            (
                "anthropic",
                403,
                r#"{"type":"error","error":{"type":"permission_error","message":"x"}}"#,
                Fault::Denied,
            ),
            (
                "anthropic",
                500,
                r#"{"type":"error","error":{"type":"api_error","message":"x"}}"#,
                Fault::Server,
            ),
            // Google, in a list as its OpenAI-compatible address sends it
            (
                "google",
                400,
                r#"[{"error":{"code":400,"message":"x","status":"INVALID_ARGUMENT","details":[{"reason":"API_KEY_INVALID"}]}}]"#,
                Fault::Key,
            ),
            (
                "google",
                429,
                r#"[{"error":{"code":429,"message":"x","status":"RESOURCE_EXHAUSTED"}}]"#,
                Fault::RateLimit,
            ),
            (
                "google",
                429,
                r#"[{"error":{"code":429,"message":"x","status":"RESOURCE_EXHAUSTED","details":[{"violations":[{"quotaId":"GenerateRequestsPerDayPerProjectPerModel-FreeTier"}]}]}}]"#,
                Fault::DailyLimit,
            ),
            (
                "google",
                402,
                r#"[{"error":{"code":402,"message":"x","status":"RESOURCE_EXHAUSTED"}}]"#,
                Fault::Credit,
            ),
            (
                "google",
                400,
                r#"[{"error":{"code":400,"message":"User location is not supported for the API use.","status":"FAILED_PRECONDITION"}}]"#,
                Fault::Region,
            ),
            (
                "google",
                503,
                r#"[{"error":{"code":503,"message":"x","status":"UNAVAILABLE"}}]"#,
                Fault::Busy,
            ),
            (
                "google",
                504,
                r#"[{"error":{"code":504,"message":"x","status":"DEADLINE_EXCEEDED"}}]"#,
                Fault::Timeout,
            ),
            // DeepSeek
            (
                "deepseek",
                402,
                r#"{"error":{"message":"Insufficient Balance"}}"#,
                Fault::Credit,
            ),
            (
                "deepseek",
                422,
                r#"{"error":{"message":"x"}}"#,
                Fault::Rejected,
            ),
            (
                "deepseek",
                429,
                r#"{"error":{"message":"x"}}"#,
                Fault::RateLimit,
            ),
            ("deepseek", 503, r#"{"error":{"message":"x"}}"#, Fault::Busy),
            // Moonshot
            (
                "moonshot",
                429,
                r#"{"error":{"type":"engine_overloaded_error","message":"The engine is currently overloaded, please try again later"}}"#,
                Fault::Busy,
            ),
            (
                "moonshot",
                429,
                r#"{"error":{"type":"exceeded_current_quota_error","message":"x"}}"#,
                Fault::Credit,
            ),
            (
                "moonshot",
                429,
                r#"{"error":{"type":"rate_limit_reached_error","message":"Organization-level RPM limit reached"}}"#,
                Fault::RateLimit,
            ),
            (
                "moonshot",
                429,
                r#"{"error":{"type":"rate_limit_reached_error","message":"Organization-level TPD limit reached"}}"#,
                Fault::DailyLimit,
            ),
            (
                "moonshot",
                400,
                r#"{"error":{"type":"invalid_request_error","message":"Your request exceeded model token limit : 262144"}}"#,
                Fault::TooLong,
            ),
            (
                "moonshot",
                400,
                r#"{"error":{"type":"content_filter","message":"x"}}"#,
                Fault::Filtered,
            ),
            (
                "moonshot",
                404,
                r#"{"error":{"type":"resource_not_found_error","message":"x"}}"#,
                Fault::Model,
            ),
            // xAI: a wrong key is a 400 there, and `error` is the text itself
            (
                "xai",
                400,
                r#"{"code":"Client specified an invalid argument","error":"Incorrect API key provided: ab***yz."}"#,
                Fault::Key,
            ),
            (
                "xai",
                403,
                r#"{"code":"The caller does not have permission","error":"x"}"#,
                Fault::Denied,
            ),
            (
                "xai",
                429,
                r#"{"code":"x","error":"Too many requests"}"#,
                Fault::RateLimit,
            ),
            // Groq
            ("groq", 498, r#"{"error":{"message":"x"}}"#, Fault::Busy),
            ("groq", 413, r#"{"error":{"message":"x"}}"#, Fault::TooLong),
            (
                "groq",
                429,
                r#"{"error":{"message":"Rate limit reached for model `m` on tokens per day (TPD): Limit 100000"}}"#,
                Fault::DailyLimit,
            ),
            (
                "groq",
                429,
                r#"{"error":{"message":"Rate limit reached for model `m` on tokens per minute (TPM): Limit 6000"}}"#,
                Fault::RateLimit,
            ),
            // Together
            (
                "together",
                402,
                r#"{"error":{"message":"x"}}"#,
                Fault::Credit,
            ),
            ("together", 529, r#"{"error":{"message":"x"}}"#, Fault::Busy),
            ("together", 524, "error code: 524", Fault::Timeout),
            // Anyone
            ("own", 405, "", Fault::Other),
            ("own", 502, "<html>Bad Gateway</html>", Fault::Server),
        ] {
            assert_eq!(read(status, body).0, fault, "{vendor} {status} {body}");
        }
    }

    #[test]
    fn the_message_is_the_one_that_says_most() {
        let said = |body: &str| read(429, body).1;
        assert_eq!(said(r#"{"error":{"message":"slow"}}"#), "slow");
        assert_eq!(said(r#"[{"error":{"message":"slow"}}]"#), "slow");
        assert_eq!(said(r#"{"code":"c","error":"slow"}"#), "slow");
        assert_eq!(said("  not json "), "not json");
        for raw in [
            r#""full""#,
            r#""{\"error\":{\"message\":\"full\"}}""#,
            r#"{"message":"full"}"#,
        ] {
            let body = format!(
                r#"{{"error":{{"message":"Provider returned error","metadata":{{"raw":{raw}}}}}}}"#
            );
            assert_eq!(said(&body), "full", "{raw}");
        }
        assert_eq!(
            said(r#"{"error":{"message":"its own words","metadata":{"raw":"full"}}}"#),
            "its own words"
        );
    }

    #[test]
    fn the_text_of_an_error_reads_back() {
        for (fault, label) in LABELS {
            let text = format!("provider returned HTTP 429 ({label}): a (b): c");
            assert_eq!(Fault::in_text(&text), Some((429, *fault, "a (b): c")));
        }
        // As older sessions have it on file.
        assert_eq!(
            Fault::in_text("provider returned HTTP 429: Provider returned error"),
            Some((429, Fault::RateLimit, "Provider returned error"))
        );
        assert_eq!(
            Fault::in_text("provider returned HTTP 405: "),
            Some((405, Fault::Other, ""))
        );
        assert_eq!(Fault::in_text("network error: x"), None);
    }
}
