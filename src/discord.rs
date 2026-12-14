use anyhow::{ensure, Context, Result};
use reqwest::{blocking::Client, Url};
use serde_json::Value;
use std::{
    io::Read,
    sync::Mutex,
    time::{Duration, Instant},
};

#[derive(Debug)]
pub struct HttpStatus(pub u16);
impl std::fmt::Display for HttpStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Discord HTTP {} (response withheld)", self.0)
    }
}
impl std::error::Error for HttpStatus {}
pub struct Discord {
    client: Client,
    base: Url,
    token: String,
    next_request: Mutex<Instant>,
    interval: Duration,
}
impl Discord {
    pub fn live(token: String) -> Result<Self> {
        ensure!(!token.trim().is_empty(), "DISCORD_BOT_TOKEN is empty");
        Self::build("https://discord.com/api/v10/", token)
    }
    pub fn mock(endpoint: &str) -> Result<Self> {
        let url = Url::parse(endpoint)?;
        ensure!(
            url.scheme() == "http" && matches!(url.host_str(), Some("127.0.0.1") | Some("[::1]")),
            "mock endpoint must be a literal loopback HTTP address"
        );
        ensure!(
            url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none(),
            "invalid mock endpoint"
        );
        Self::build(
            &format!("{}/", endpoint.trim_end_matches('/')),
            "mock-token".into(),
        )
    }
    fn build(base: &str, token: String) -> Result<Self> {
        Ok(Self {
            client: Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(30))
                .connect_timeout(Duration::from_secs(10))
                .user_agent("DiscordBot (https://github.com/discourse/discourse, 20261105)")
                .build()?,
            base: Url::parse(base)?,
            token,
            next_request: Mutex::new(Instant::now()),
            interval: if base.starts_with("https://discord.com/") {
                Duration::from_millis(25)
            } else {
                Duration::ZERO
            },
        })
    }
    pub fn get(&self, path: &str, query: &[(&str, String)]) -> Result<Value> {
        ensure!(
            !path.starts_with('/')
                && !path.contains("..")
                && !path.contains(':')
                && !path.contains('?'),
            "invalid API route"
        );
        let url = self.base.join(path)?;
        // Hold the lock across retries and cooldowns so all callers remain serial.
        let mut next = self
            .next_request
            .lock()
            .map_err(|_| anyhow::anyhow!("Discord request lock poisoned"))?;
        for attempt in 0..4 {
            std::thread::sleep(next.saturating_duration_since(Instant::now()));
            *next = Instant::now() + self.interval;
            let response = match self
                .client
                .get(url.clone())
                .header("Authorization", format!("Bot {}", self.token))
                .query(query)
                .send()
            {
                Ok(r) => r,
                Err(_) => {
                    if attempt == 3 {
                        anyhow::bail!("Discord transport failed after 4 attempts")
                    }
                    std::thread::sleep(Duration::from_millis(250 << attempt));
                    continue;
                }
            };
            let status = response.status();
            let retry = response
                .headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned);
            let remaining = response
                .headers()
                .get("x-ratelimit-remaining")
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned);
            let reset = response
                .headers()
                .get("x-ratelimit-reset-after")
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.parse::<f64>().ok());
            let mut bytes = Vec::new();
            response
                .take(16 * 1024 * 1024 + 1)
                .read_to_end(&mut bytes)?;
            ensure!(
                bytes.len() <= 16 * 1024 * 1024,
                "Discord response exceeds 16 MiB"
            );
            if status.as_u16() == 429 {
                ensure!(attempt < 3, "Discord rate-limit retry budget exhausted");
                wait(retry_delay(retry.as_deref(), reset, &bytes)?)?;
                continue;
            }
            // Conservatively pause all routes when any bucket is exhausted.
            if remaining.as_deref() == Some("0") {
                wait(reset.context("rate-limit reset missing")?)?;
            }
            if status.is_server_error() && attempt < 3 {
                std::thread::sleep(Duration::from_millis(250 << attempt));
                continue;
            }
            if !status.is_success() {
                return Err(HttpStatus(status.as_u16()).into());
            }
            return serde_json::from_slice(&bytes).context("Discord returned invalid JSON");
        }
        anyhow::bail!("Discord request budget exhausted")
    }
    pub fn doctor(&self) -> Result<Value> {
        let application = self.get("applications/@me", &[])?;
        let flags = application["flags"]
            .as_u64()
            .context("missing application flags")?;
        ensure!(
            flags & ((1 << 18) | (1 << 19)) != 0,
            "Message Content access is not enabled; export would silently omit content"
        );
        Ok(serde_json::json!({"application_id":application["id"],"message_content":true}))
    }
}
fn wait(seconds: f64) -> Result<()> {
    let delay =
        Duration::try_from_secs_f64(seconds).context("invalid Discord rate-limit duration")?;
    let deadline = Instant::now()
        .checked_add(delay)
        .context("Discord cooldown exceeds clock range")?;
    if seconds >= 1.0 {
        eprintln!("Discord rate limit: waiting {seconds:.3}s");
    }
    while Instant::now() < deadline {
        std::thread::sleep(
            deadline
                .saturating_duration_since(Instant::now())
                .min(Duration::from_secs(30)),
        );
    }
    Ok(())
}

fn retry_delay(header: Option<&str>, reset: Option<f64>, bytes: &[u8]) -> Result<f64> {
    let header = header
        .map(str::parse::<f64>)
        .transpose()
        .context("invalid Retry-After header")?;
    let body = serde_json::from_slice::<Value>(bytes)
        .ok()
        .and_then(|v| v["retry_after"].as_f64());
    ensure!(
        header.is_some() || body.is_some(),
        "missing Retry-After / retry_after"
    );
    let mut delay: f64 = 0.0;
    for seconds in header.into_iter().chain(body).chain(reset) {
        Duration::try_from_secs_f64(seconds).context("invalid Discord rate-limit duration")?;
        delay = delay.max(seconds);
    }
    Ok(delay)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn real_http_cooldowns_apply_across_routes_and_header_only_429() {
        use std::io::Write;
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let client = Discord::mock(&format!("http://{}", server.local_addr().unwrap())).unwrap();
        let worker = std::thread::spawn(move || {
            let mut times = Vec::new();
            for (status, headers, body) in [
                (
                    "200 OK",
                    "X-RateLimit-Remaining: 0\r\nX-RateLimit-Reset-After: 0.06\r\n",
                    "{}",
                ),
                (
                    "429 Too Many Requests",
                    "Retry-After: 0.06\r\nX-RateLimit-Global: true\r\n",
                    "limited",
                ),
                ("200 OK", "", "{}"),
            ] {
                let (mut stream, _) = server.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") {
                    let mut byte = [0];
                    stream.read_exact(&mut byte).unwrap();
                    request.push(byte[0]);
                }
                times.push(Instant::now());
                write!(stream, "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {}\r\n{headers}\r\n{body}", body.len()).unwrap();
            }
            times
        });
        client.get("channels/1/messages", &[]).unwrap();
        client.get("guilds/2/channels", &[]).unwrap();
        let times = worker.join().unwrap();
        assert!(times[1].duration_since(times[0]) >= Duration::from_millis(60));
        assert!(times[2].duration_since(times[1]) >= Duration::from_millis(60));
    }

    #[test]
    fn retry_delays_support_long_fractional_waits_and_header_only_responses() {
        assert_eq!(
            retry_delay(Some("65.25"), None, b"not JSON").unwrap(),
            65.25
        );
        assert_eq!(
            retry_delay(Some("65"), Some(70.5), br#"{"retry_after":66}"#).unwrap(),
            70.5
        );
        assert_eq!(
            retry_delay(None, None, br#"{"retry_after":0.01,"global":true}"#).unwrap(),
            0.01
        );
        for value in ["NaN", "inf", "-1", "1e300", "invalid"] {
            assert!(retry_delay(Some(value), None, b"{}").is_err());
        }
        assert!(retry_delay(None, None, b"{}").is_err());
    }
}
