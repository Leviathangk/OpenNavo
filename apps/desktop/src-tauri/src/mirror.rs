use crate::{AppError, model::*};
use std::{
    error::Error as _,
    time::{Duration, Instant},
};
pub const VARIABLES: [(&str, &str); 4] = [
    ("HOMEBREW_API_DOMAIN", "apiDomain"),
    ("HOMEBREW_BOTTLE_DOMAIN", "bottleDomain"),
    ("HOMEBREW_BREW_GIT_REMOTE", "brewGitRemote"),
    ("HOMEBREW_CORE_GIT_REMOTE", "coreGitRemote"),
];
pub fn validate_url(value: &str) -> Result<(), AppError> {
    if value.len() > 4096 || value.chars().any(char::is_control) {
        return Err(AppError::new("E_INVALID_ARG", "mirror_url"));
    }
    let url =
        reqwest::Url::parse(value).map_err(|_| AppError::new("E_INVALID_ARG", "mirror_url"))?;
    if url.scheme() != "https"
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return Err(AppError::new("E_INVALID_ARG", "mirror_url"));
    }
    Ok(())
}
pub fn normalize(mut choice: MirrorChoice) -> Result<MirrorChoice, AppError> {
    crate::brew::args::validate_token(&choice.key)?;
    if choice.key == "official" {
        choice.api_domain = None;
        choice.bottle_domain = None;
        choice.brew_git_remote = None;
        choice.core_git_remote = None;
    }
    for value in [
        &choice.api_domain,
        &choice.bottle_domain,
        &choice.brew_git_remote,
        &choice.core_git_remote,
    ]
    .into_iter()
    .flatten()
    {
        validate_url(value)?;
    }
    Ok(choice)
}
pub fn variables(choice: &MirrorChoice) -> Vec<(&'static str, &str)> {
    if choice.key == "official" {
        return Vec::new();
    }
    [
        (&VARIABLES[0].0, &choice.api_domain),
        (&VARIABLES[1].0, &choice.bottle_domain),
        (&VARIABLES[2].0, &choice.brew_git_remote),
        (&VARIABLES[3].0, &choice.core_git_remote),
    ]
    .into_iter()
    .filter_map(|(key, value)| value.as_deref().map(|value| (*key, value)))
    .collect()
}
pub fn choice(input: &MirrorInput) -> MirrorChoice {
    MirrorChoice {
        key: input.key.clone(),
        api_domain: input.api_domain.clone(),
        bottle_domain: input.bottle_domain.clone(),
        brew_git_remote: input.brew_git_remote.clone(),
        core_git_remote: input.core_git_remote.clone(),
    }
}

fn normalize_api_domain(value: &str) -> Result<String, AppError> {
    validate_url(value)?;
    let url = reqwest::Url::parse(value)
        .map_err(|_| AppError::new("E_INVALID_ARG", "mirror_api_domain"))?;
    if url.query().is_some() {
        return Err(AppError::new("E_INVALID_ARG", "mirror_api_domain"));
    }
    Ok(url.as_str().trim_end_matches('/').to_owned())
}

pub fn normalize_custom(mut input: MirrorInput) -> Result<MirrorInput, AppError> {
    crate::brew::args::validate_token(&input.key)?;
    if !input.key.starts_with("custom-") {
        return Err(AppError::new("E_INVALID_ARG", "custom_mirror_key"));
    }
    if input.name.chars().any(char::is_control) {
        return Err(AppError::new("E_INVALID_ARG", "custom_mirror_name"));
    }
    input.name = input.name.trim().to_owned();
    if input.name.is_empty()
        || input.name.chars().count() > 120
        || input.name.chars().any(char::is_control)
    {
        return Err(AppError::new("E_INVALID_ARG", "custom_mirror_name"));
    }
    for value in [
        &mut input.api_domain,
        &mut input.bottle_domain,
        &mut input.brew_git_remote,
        &mut input.core_git_remote,
    ] {
        if value
            .as_ref()
            .is_some_and(|url| url.chars().any(char::is_control))
        {
            return Err(AppError::new("E_INVALID_ARG", "mirror_url"));
        }
        *value = value
            .as_ref()
            .map(|url| url.trim().to_owned())
            .filter(|url| !url.is_empty());
        if let Some(url) = value {
            validate_url(url)?;
        }
    }
    if let Some(api) = &mut input.api_domain {
        *api = normalize_api_domain(api)?;
    }
    input.probe_url = if let Some(api) = &input.api_domain {
        // Homebrew builds API requests by concatenating "domain/endpoint".
        format!("{api}/cask.jws.json")
    } else {
        [
            &input.bottle_domain,
            &input.brew_git_remote,
            &input.core_git_remote,
        ]
        .into_iter()
        .flatten()
        .next()
        .cloned()
        .ok_or_else(|| AppError::new("E_INVALID_ARG", "custom_mirror_empty"))?
    };
    validate_url(&input.probe_url)?;
    Ok(input)
}
/// Text for Settings to copy, never executed or written to shell configuration; URLs remain single-quoted strings.
pub fn terminal_environment(choice: &MirrorChoice) -> Result<String, AppError> {
    let choice = normalize(choice.clone())?;
    if choice.key == "official" {
        // One variable per line, matching export formatting, to avoid a long command in Settings.
        return Ok(VARIABLES
            .iter()
            .map(|(name, _)| format!("unset {name}"))
            .collect::<Vec<_>>()
            .join("\n"));
    }
    Ok(variables(&choice)
        .into_iter()
        .map(|(key, value)| format!("export {key}='{}'", value.replace('\'', "'\\''")))
        .collect::<Vec<_>>()
        .join("\n"))
}
fn network_error(error: &reqwest::Error) -> String {
    if error.is_timeout() {
        return "timeout".into();
    }
    let mut reason = error.to_string().to_lowercase();
    let mut source = error.source();
    while let Some(next) = source {
        reason.push_str(&next.to_string().to_lowercase());
        source = next.source();
    }
    if reason.contains("dns") || reason.contains("resolve") || reason.contains("getaddrinfo") {
        "dns"
    } else if reason.contains("tls") || reason.contains("certificate") || reason.contains("ssl") {
        "tls"
    } else {
        "connect"
    }
    .into()
}
pub async fn probe(mirrors: Vec<MirrorInput>) -> Result<Vec<MirrorProbe>, AppError> {
    probe_with_timeout(mirrors, Duration::from_secs(5)).await
}
pub async fn probe_with_timeout(
    mirrors: Vec<MirrorInput>,
    timeout: Duration,
) -> Result<Vec<MirrorProbe>, AppError> {
    probe_with_options(mirrors, timeout, false).await
}

pub(crate) async fn probe_with_options(
    mirrors: Vec<MirrorInput>,
    timeout: Duration,
    allow_loopback_http_test: bool,
) -> Result<Vec<MirrorProbe>, AppError> {
    if mirrors.len() > 32 {
        return Err(AppError::new("E_INVALID_ARG", "mirror_count"));
    }
    let mut identities = std::collections::HashSet::new();
    for input in &mirrors {
        crate::brew::args::validate_token(&input.key)?;
        if !identities.insert(&input.key) {
            return Err(AppError::new("E_INVALID_ARG", "mirror_duplicate"));
        }
        if allow_loopback_http_test {
            let url = reqwest::Url::parse(&input.probe_url)
                .map_err(|_| AppError::new("E_INVALID_ARG", "mirror_url"))?;
            let loopback = matches!(url.host_str(), Some("127.0.0.1" | "::1" | "[::1]"));
            if !(url.scheme() == "http" && loopback) {
                validate_url(&input.probe_url)?;
            }
        } else {
            validate_url(&input.probe_url)?;
        }
    }
    let client = reqwest::Client::builder()
        .https_only(!allow_loopback_http_test)
        .timeout(timeout)
        .connect_timeout(timeout)
        .redirect(reqwest::redirect::Policy::limited(5))
        .user_agent(concat!("OpenNavo/", env!("CARGO_PKG_VERSION")))
        .build()?;
    let mut results = Vec::new();
    let mut inputs = mirrors.into_iter().enumerate();
    let mut workers = tokio::task::JoinSet::new();
    for _ in 0..4 {
        if let Some((index, input)) = inputs.next() {
            launch(&mut workers, client.clone(), index, input);
        }
    }
    while let Some(result) = workers.join_next().await {
        results.push(result.map_err(|e| {
            AppError::new("E_NETWORK", "mirror_probe_task").with_detail(e.to_string())
        })?);
        if let Some((index, input)) = inputs.next() {
            launch(&mut workers, client.clone(), index, input);
        }
    }
    results.sort_by_key(|r| r.0);
    Ok(results.into_iter().map(|r| r.1).collect())
}
fn launch(
    workers: &mut tokio::task::JoinSet<(usize, MirrorProbe)>,
    client: reqwest::Client,
    index: usize,
    input: MirrorInput,
) {
    workers.spawn(async move {
        let start = Instant::now();
        let result = match client.head(input.probe_url).send().await {
            Ok(response) => {
                let status = response.status();
                let ok = status.is_success();
                MirrorProbe {
                    key: input.key,
                    ok,
                    latency_ms: ok
                        .then(|| start.elapsed().as_millis().min(u32::MAX as u128) as u32),
                    status: Some(status.as_u16()),
                    error: (!ok).then(|| format!("http_{}", status.as_u16())),
                }
            }
            Err(error) => MirrorProbe {
                key: input.key,
                ok: false,
                latency_ms: None,
                status: None,
                error: Some(network_error(&error)),
            },
        };
        (index, result)
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };

    fn input(key: &str, url: String) -> MirrorInput {
        MirrorInput {
            key: key.into(),
            name: key.into(),
            probe_url: url,
            api_domain: None,
            bottle_domain: None,
            brew_git_remote: None,
            core_git_remote: None,
        }
    }

    #[tokio::test]
    async fn four_head_results_status_timeout_and_concurrency_limit() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let active = Arc::new(AtomicUsize::new(0));
        let max = Arc::new(AtomicUsize::new(0));
        let saw_head = Arc::new(AtomicUsize::new(0));
        let count = saw_head.clone();
        let maximum = max.clone();
        let server = tokio::spawn(async move {
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                let active = active.clone();
                let maximum = maximum.clone();
                let count = count.clone();
                tokio::spawn(async move {
                    let now = active.fetch_add(1, Ordering::SeqCst) + 1;
                    maximum.fetch_max(now, Ordering::SeqCst);
                    let mut bytes = [0u8; 4096];
                    let size = stream.read(&mut bytes).await.unwrap_or(0);
                    let request = String::from_utf8_lossy(&bytes[..size]);
                    if request.starts_with("HEAD ") {
                        count.fetch_add(1, Ordering::SeqCst);
                    }
                    let timeout = request.contains("/slow ");
                    let bad = request.contains("/bad ");
                    tokio::time::sleep(Duration::from_millis(if timeout { 300 } else { 10 })).await;
                    let code = if bad { 404 } else { 200 };
                    let _ = stream
                        .write_all(
                            format!(
                                "HTTP/1.1 {code} Test\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                            )
                            .as_bytes(),
                        )
                        .await;
                    active.fetch_sub(1, Ordering::SeqCst);
                });
            }
        });
        let results = probe_with_options(
            vec![
                input("official", format!("{base}/ok")),
                input("tuna", format!("{base}/ok")),
                input("ustc", format!("{base}/bad")),
                input("aliyun", format!("{base}/slow")),
            ],
            Duration::from_millis(100),
            true,
        )
        .await
        .unwrap();
        assert_eq!(results.len(), 4);
        assert_eq!(
            results.iter().map(|i| i.key.as_str()).collect::<Vec<_>>(),
            ["official", "tuna", "ustc", "aliyun"]
        );
        assert!(results[0].ok && results[1].ok);
        assert_eq!(results[2].status, Some(404));
        assert_eq!(results[2].error.as_deref(), Some("http_404"));
        assert_eq!(results[3].error.as_deref(), Some("timeout"));
        assert!(results[3].latency_ms.is_none());
        tokio::time::sleep(Duration::from_millis(220)).await;
        max.store(0, Ordering::SeqCst);
        let values = (0..12)
            .map(|n| input(&format!("mirror{n}"), format!("{base}/ok")))
            .collect();
        assert!(
            probe_with_options(values, Duration::from_secs(5), true)
                .await
                .unwrap()
                .iter()
                .all(|i| i.ok)
        );
        assert_eq!(max.load(Ordering::SeqCst), 4);
        assert_eq!(saw_head.load(Ordering::SeqCst), 16);
        assert!(
            probe_with_options(
                vec![
                    input("duplicate", format!("{base}/ok")),
                    input("duplicate", format!("{base}/ok"))
                ],
                Duration::from_secs(5),
                true,
            )
            .await
            .is_err()
        );
        server.abort();
        let _ = server.await;
    }
}
