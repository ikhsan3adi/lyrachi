use std::time::Duration;

use reqwest::StatusCode;
use serde::{Deserialize, Deserializer};
use tokio_util::sync::CancellationToken;
use tracing::warn;

use super::http;
use super::sanitize::normalize_for_match;
use super::score;
use super::{
    CandidateSummary, LyricProvider, Provider, ProviderAnswer, ProviderCapabilities, ProviderError,
    TrackQuery,
};
use crate::core::normalize::normalize_track_checked;
use crate::core::parse::lrc::parse_lrc;
use crate::core::parse::ttml::parse_ttml;

const BASE_URL: &str = "https://lrc.red";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(8);
const DURATION_TOLERANCE_SEC: f64 = 5.0;
const USER_AGENT: &str = concat!(
    "lyrachi v",
    env!("CARGO_PKG_VERSION"),
    " (https://github.com/ikhsan3adi/lyrachi; ikhsan3adi@proton.me)"
);

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
struct SearchResponse {
    #[serde(deserialize_with = "null_as_default")]
    hits: Vec<Hit>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
struct Hit {
    #[serde(deserialize_with = "null_as_default")]
    isrc: String,
    #[serde(deserialize_with = "null_as_default")]
    title: String,
    #[serde(deserialize_with = "null_as_default")]
    artist: String,
    album: Option<String>,
    duration: Option<f64>,
}

fn null_as_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    T: Default + Deserialize<'de>,
    D: Deserializer<'de>,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

pub struct LrcRedProvider {
    client: reqwest::Client,
    base_url: String,
}

impl LrcRedProvider {
    pub fn new() -> Result<Self, ProviderError> {
        Self::with_base_url(BASE_URL)
    }

    pub fn with_base_url(base_url: impl Into<String>) -> Result<Self, ProviderError> {
        let client = http::client_builder()
            .user_agent(USER_AGENT)
            .timeout(REQUEST_TIMEOUT)
            .build()?;
        let base_url = base_url.into().trim_end_matches('/').to_string();

        Ok(Self { client, base_url })
    }

    pub async fn resolve(
        &self,
        query: &TrackQuery,
    ) -> Result<Option<ProviderAnswer>, ProviderError> {
        self.resolve_with_cancel(query, &CancellationToken::new())
            .await
    }

    pub async fn resolve_with_cancel(
        &self,
        query: &TrackQuery,
        cancel: &CancellationToken,
    ) -> Result<Option<ProviderAnswer>, ProviderError> {
        if cancel.is_cancelled() {
            return Err(ProviderError::Cancelled);
        }
        if !query.is_usable() || query.canonical.norm_artist.is_empty() {
            return Ok(None);
        }

        let hits = self.search(&initial_search_query(query), cancel).await?;
        let mut best = select_best(query, &hits);
        if best.is_none() && query.duration_ms.is_some_and(|duration| duration > 0) {
            let title = search_title(&query.title);
            if !title.is_empty() && title != query.title {
                let hits = self.search(&strip_apostrophes(&title), cancel).await?;
                best = select_best(query, &hits);
            }
        }
        let Some((isrc, confidence)) = best else {
            return Ok(None);
        };
        let Some(isrc) = valid_isrc(&isrc) else {
            return Ok(None);
        };

        self.fetch_answer(&isrc, confidence, query, cancel).await
    }

    pub async fn search_candidates(
        &self,
        query: &TrackQuery,
        cancel: &CancellationToken,
    ) -> Result<Vec<CandidateSummary>, ProviderError> {
        let Some(answer) = self.resolve_with_cancel(query, cancel).await? else {
            return Ok(Vec::new());
        };

        Ok(vec![CandidateSummary {
            provider: Provider::LrcRed,
            source_track_id: answer.track.source_track_id.clone(),
            title: query.title.clone(),
            artist: (!query.artist.is_empty()).then(|| query.artist.clone()),
            album: query.album.clone(),
            duration_ms: query.duration_ms,
            tier: answer.tier,
            confidence: answer.confidence,
            local_path: None,
            browse_hint: None,
            query_duration_ms: query.duration_ms,
            query_user_offset_ms: query.user_offset_ms,
            hydrated: Some(answer),
        }])
    }

    async fn get(
        &self,
        path: &str,
        query: Option<&str>,
        cancel: &CancellationToken,
    ) -> Result<Option<String>, ProviderError> {
        if cancel.is_cancelled() {
            return Err(ProviderError::Cancelled);
        }
        let mut request = self.client.get(format!("{}{}", self.base_url, path));
        if let Some(query) = query {
            request = request.query(&[("q", query)]);
        }
        let response = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(ProviderError::Cancelled),
            result = request.send() => result?,
        };

        match response.status() {
            StatusCode::NOT_FOUND => Ok(None),
            StatusCode::TOO_MANY_REQUESTS => Err(ProviderError::RateLimited {
                retry_after_ms: http::retry_after_ms(&response),
            }),
            status if status.is_success() => {
                let body = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => return Err(ProviderError::Cancelled),
                    result = http::read_limited_text(response) => result?,
                };
                Ok(Some(body))
            }
            status if status.is_client_error() => Err(ProviderError::Invalid(format!(
                "lrc.red returned HTTP {status}"
            ))),
            status => Err(ProviderError::Unavailable(format!(
                "lrc.red returned HTTP {status}"
            ))),
        }
    }

    async fn search(
        &self,
        query: &str,
        cancel: &CancellationToken,
    ) -> Result<Vec<Hit>, ProviderError> {
        if query.trim().is_empty() {
            return Ok(Vec::new());
        }
        let Some(body) = self.get("/search.json", Some(query), cancel).await? else {
            return Ok(Vec::new());
        };
        let parsed: SearchResponse = serde_json::from_str(&body).map_err(|error| {
            ProviderError::Invalid(format!("invalid lrc.red search response: {error}"))
        })?;
        Ok(parsed.hits)
    }

    async fn fetch_answer(
        &self,
        isrc: &str,
        confidence: f32,
        query: &TrackQuery,
        cancel: &CancellationToken,
    ) -> Result<Option<ProviderAnswer>, ProviderError> {
        let mut ttml_error = None;
        if let Some(ttml) = self.get(&format!("/s/{isrc}.ttml"), None, cancel).await? {
            match parse_ttml(&ttml, Provider::LrcRed.as_str()) {
                Ok(mut track) if !track.lines.is_empty() => {
                    track.source_track_id = Some(isrc.to_string());
                    track.match_confidence = confidence;
                    track.user_offset_ms = query.user_offset_ms;
                    return Ok(Some(ProviderAnswer::new(Provider::LrcRed, track)));
                }
                Ok(_) => {
                    ttml_error = Some(ProviderError::Invalid(
                        "lrc.red TTML contains no lyric lines".to_string(),
                    ));
                }
                Err(error) => {
                    warn!(%error, isrc, "invalid lrc.red TTML; falling back to LRC");
                    ttml_error = Some(error);
                }
            }
        }

        let Some(lrc) = self.get(&format!("/s/{isrc}.lrc"), None, cancel).await? else {
            return ttml_error.map_or(Ok(None), Err);
        };
        let parsed = parse_lrc(&lrc, query.duration_ms)
            .map_err(|error| ProviderError::Invalid(format!("invalid lrc.red LRC: {error}")))?;
        let track = normalize_track_checked(
            parsed,
            Provider::LrcRed.as_str(),
            Some(isrc.to_string()),
            confidence,
            query.duration_ms,
            query.user_offset_ms,
        )
        .map_err(|error| ProviderError::Invalid(error.to_string()))?;
        if track.lines.is_empty() {
            return ttml_error.map_or(Ok(None), Err);
        }

        Ok(Some(ProviderAnswer::new(Provider::LrcRed, track)))
    }
}

impl LyricProvider for LrcRedProvider {
    fn id(&self) -> Provider {
        Provider::LrcRed
    }

    fn capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities {
            supports_search: false,
            needs_hydration: false,
            max_candidates: 1,
        }
    }

    fn rate_limited(&self) -> bool {
        true
    }

    fn resolve<'a>(
        &'a self,
        query: &'a TrackQuery,
        cancel: &'a CancellationToken,
    ) -> crate::media::BoxFuture<'a, Result<Option<ProviderAnswer>, ProviderError>> {
        Box::pin(self.resolve_with_cancel(query, cancel))
    }

    fn search_candidates<'a>(
        &'a self,
        query: &'a TrackQuery,
        cancel: &'a CancellationToken,
    ) -> crate::media::BoxFuture<'a, Result<Vec<CandidateSummary>, ProviderError>> {
        Box::pin(self.search_candidates(query, cancel))
    }

    fn hydrate_candidate<'a>(
        &'a self,
        _summary: &'a CandidateSummary,
        _limiter: Option<&'a crate::providers::engine::TokenBucketRateLimiter>,
        _cancel: &'a CancellationToken,
    ) -> crate::media::BoxFuture<'a, Result<Option<ProviderAnswer>, ProviderError>> {
        Box::pin(async { Ok(None) })
    }
}

fn initial_search_query(query: &TrackQuery) -> String {
    strip_apostrophes(&format!("{} {}", query.title, query.artist))
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn strip_apostrophes(input: &str) -> String {
    input
        .chars()
        .filter(|character| {
            !matches!(
                character,
                '\'' | '\u{2018}' | '\u{2019}' | '\u{02BC}' | '`' | '\u{00B4}'
            )
        })
        .collect()
}

fn search_title(title: &str) -> String {
    let title = title.split('|').next().unwrap_or_default();
    let mut depth = 0_u32;
    let mut out = String::new();
    for character in title.chars() {
        match character {
            '(' | '[' | '\u{3010}' | '\u{FF08}' => depth = depth.saturating_add(1),
            ')' | ']' | '\u{3011}' | '\u{FF09}' => depth = depth.saturating_sub(1),
            _ if depth == 0 => out.push(character),
            _ => {}
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn valid_isrc(raw: &str) -> Option<String> {
    let isrc = raw.trim().to_ascii_uppercase();
    let bytes = isrc.as_bytes();
    let valid = bytes.len() == 12
        && bytes[..2].iter().all(u8::is_ascii_alphabetic)
        && bytes[2..5].iter().all(u8::is_ascii_alphanumeric)
        && bytes[5..].iter().all(u8::is_ascii_digit);
    valid.then_some(isrc)
}

fn select_best(query: &TrackQuery, hits: &[Hit]) -> Option<(String, f32)> {
    let query_duration = query
        .duration_sec()
        .filter(|duration| duration.is_finite() && *duration > 0.0);
    let mut candidates = hits
        .iter()
        .filter_map(|hit| {
            let hit_duration = hit
                .duration
                .filter(|duration| duration.is_finite() && *duration > 0.0);
            if let (Some(query_duration), Some(hit_duration)) = (query_duration, hit_duration)
                && (query_duration - hit_duration).abs() > DURATION_TOLERANCE_SEC
            {
                return None;
            }
            let confidence = score::score_metadata(query, &hit.title, &hit.artist, hit_duration);
            if !score::is_confident(confidence) {
                return None;
            }
            Some((hit, confidence, hit_duration))
        })
        .collect::<Vec<_>>();

    candidates.sort_by(
        |(left, left_confidence, left_duration), (right, right_confidence, right_duration)| {
            right_confidence
                .total_cmp(left_confidence)
                .then_with(|| {
                    let left_exact = normalize_for_match(&left.title) == query.canonical.norm_title;
                    let right_exact =
                        normalize_for_match(&right.title) == query.canonical.norm_title;
                    right_exact.cmp(&left_exact)
                })
                .then_with(|| {
                    let left_album = album_matches(query, left.album.as_deref());
                    let right_album = album_matches(query, right.album.as_deref());
                    right_album.cmp(&left_album)
                })
                .then_with(|| {
                    let left_gap = duration_gap(query_duration, *left_duration);
                    let right_gap = duration_gap(query_duration, *right_duration);
                    left_gap.total_cmp(&right_gap)
                })
                .then_with(|| left.isrc.cmp(&right.isrc))
        },
    );

    candidates
        .into_iter()
        .next()
        .map(|(hit, confidence, _)| (hit.isrc.clone(), confidence))
}

fn album_matches(query: &TrackQuery, album: Option<&str>) -> bool {
    let Some(query_album) = query.canonical.norm_album.as_deref() else {
        return false;
    };
    album.is_some_and(|album| normalize_for_match(album) == query_album)
}

fn duration_gap(query_duration: Option<f64>, hit_duration: Option<f64>) -> f64 {
    match (query_duration, hit_duration) {
        (Some(query), Some(hit)) => (query - hit).abs(),
        _ => f64::INFINITY,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::*;
    use crate::core::model::{AnnotationKind, LineRole, SyncGranularity};
    use crate::media::TrackMeta;
    use crate::providers::Tier;

    fn query() -> TrackQuery {
        TrackQuery::from_meta(
            &TrackMeta {
                title: "Yellow".to_string(),
                artist: "Coldplay".to_string(),
                album: Some("Parachutes".to_string()),
                duration_ms: Some(267_000),
                track_id: None,
                url: None,
            },
            0,
        )
    }

    fn query_with(title: &str, artist: &str, duration_ms: Option<u64>) -> TrackQuery {
        TrackQuery::from_meta(
            &TrackMeta {
                title: title.to_string(),
                artist: artist.to_string(),
                album: None,
                duration_ms,
                track_id: None,
                url: None,
            },
            0,
        )
    }

    fn expected_user_agent() -> String {
        format!(
            "lyrachi v{} (https://github.com/ikhsan3adi/lyrachi; ikhsan3adi@proton.me)",
            env!("CARGO_PKG_VERSION")
        )
    }

    struct MockResponse {
        status: &'static str,
        headers: Vec<(&'static str, &'static str)>,
        body: String,
    }

    impl MockResponse {
        fn new(status: &'static str, body: impl Into<String>) -> Self {
            Self {
                status,
                headers: Vec::new(),
                body: body.into(),
            }
        }

        fn header(mut self, name: &'static str, value: &'static str) -> Self {
            self.headers.push((name, value));
            self
        }
    }

    #[derive(Debug, Clone)]
    struct RecordedRequest {
        target: String,
        user_agent: Option<String>,
    }

    async fn spawn_mock_server(
        responses: Vec<MockResponse>,
    ) -> (
        String,
        Arc<Mutex<Vec<RecordedRequest>>>,
        tokio::task::JoinHandle<()>,
    ) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&requests);
        let mut queue = VecDeque::from(responses);

        let handle = tokio::spawn(async move {
            while let Some(response) = queue.pop_front() {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut buffer = [0_u8; 4096];
                let count = stream.read(&mut buffer).await.unwrap();
                let request = String::from_utf8_lossy(&buffer[..count]);
                let target = request
                    .lines()
                    .next()
                    .and_then(|line| line.split_whitespace().nth(1))
                    .unwrap_or_default()
                    .to_string();
                let user_agent = request.lines().find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("user-agent")
                        .then(|| value.trim().to_string())
                });
                recorded
                    .lock()
                    .unwrap()
                    .push(RecordedRequest { target, user_agent });

                let headers = response
                    .headers
                    .iter()
                    .map(|(name, value)| format!("{name}: {value}\r\n"))
                    .collect::<String>();
                let raw = format!(
                    "HTTP/1.1 {}\r\nContent-Length: {}\r\nConnection: close\r\n{headers}\r\n{}",
                    response.status,
                    response.body.len(),
                    response.body
                );
                let _ = stream.write_all(raw.as_bytes()).await;
            }
        });

        (format!("http://{address}"), requests, handle)
    }

    fn search_fixture() -> &'static str {
        include_str!("../../tests/fixtures/lrcred_search.json")
    }

    fn ttml_fixture() -> &'static str {
        include_str!("../../tests/fixtures/lrcred.ttml")
    }

    fn lrc_fixture() -> &'static str {
        include_str!("../../tests/fixtures/lrcred.lrc")
    }

    #[tokio::test]
    async fn resolves_search_hit_and_ttml_with_dedicated_user_agent() {
        let (base, requests, server) = spawn_mock_server(vec![
            MockResponse::new("200 OK", search_fixture()),
            MockResponse::new("200 OK", ttml_fixture()),
        ])
        .await;
        let provider = LrcRedProvider::with_base_url(&base).unwrap();

        let answer = provider.resolve(&query()).await.unwrap().unwrap();

        assert_eq!(answer.provider, Provider::LrcRed);
        assert_eq!(answer.tier, Tier::Word);
        assert!(answer.confidence >= 0.65);
        assert_eq!(answer.track.source_provider, "lrcred");
        assert_eq!(
            answer.track.source_track_id.as_deref(),
            Some("USAAA0000001")
        );
        assert_eq!(answer.track.granularity, SyncGranularity::Word);
        assert_eq!(answer.track.lines.len(), 3);
        let first = &answer.track.lines[0];
        assert_eq!(first.text, "Hold the line");
        assert_eq!(first.role, LineRole::Primary);
        assert_eq!(answer.track.lines[1].role, LineRole::DuetSecondary);
        assert!(answer.track.lines[2].annotations.iter().any(|annotation| {
            annotation.kind == AnnotationKind::Background && annotation.text == "(echo)"
        }));

        {
            let requests = requests.lock().unwrap();
            assert_eq!(requests.len(), 2);
            assert!(requests[0].target.starts_with("/search.json?q=Yellow"));
            assert!(requests[0].target.contains("Coldplay"));
            assert_eq!(requests[1].target, "/s/USAAA0000001.ttml");
            assert_eq!(
                requests[0].user_agent.as_deref(),
                Some(expected_user_agent().as_str())
            );
            assert_eq!(
                requests[1].user_agent.as_deref(),
                Some(expected_user_agent().as_str())
            );
        }
        server.await.unwrap();
    }

    #[tokio::test]
    async fn strips_apostrophes_from_the_search_query() {
        let body = r#"{"hits":[{"isrc":"USAAA0000001","title":"Dont Panic","artist":"Coldplay","duration":160.0}],"next":null}"#;
        let (base, requests, server) = spawn_mock_server(vec![
            MockResponse::new("200 OK", body),
            MockResponse::new("200 OK", ttml_fixture()),
        ])
        .await;
        let provider = LrcRedProvider::with_base_url(&base).unwrap();
        let query = query_with("Don't Panic", "Coldplay", None);

        let answer = provider.resolve(&query).await.unwrap().unwrap();

        assert_eq!(answer.provider, Provider::LrcRed);
        {
            let requests = requests.lock().unwrap();
            assert!(requests[0].target.contains("Dont+Panic+Coldplay"));
            assert!(!requests[0].target.contains("%27"));
        }
        server.await.unwrap();
    }

    #[tokio::test]
    async fn falls_back_to_lrc_when_ttml_is_missing() {
        let (base, requests, server) = spawn_mock_server(vec![
            MockResponse::new("200 OK", search_fixture()),
            MockResponse::new("404 Not Found", ""),
            MockResponse::new("200 OK", lrc_fixture()),
        ])
        .await;
        let provider = LrcRedProvider::with_base_url(&base).unwrap();

        let answer = provider.resolve(&query()).await.unwrap().unwrap();

        assert_eq!(answer.provider, Provider::LrcRed);
        assert_eq!(answer.tier, Tier::Word);
        assert_eq!(answer.track.source_provider, "lrcred");
        assert_eq!(
            answer.track.source_track_id.as_deref(),
            Some("USAAA0000001")
        );
        assert_eq!(answer.track.lines.len(), 2);
        assert_eq!(answer.track.lines[0].text, "Hold the line");
        {
            let requests = requests.lock().unwrap();
            assert_eq!(requests[1].target, "/s/USAAA0000001.ttml");
            assert_eq!(requests[2].target, "/s/USAAA0000001.lrc");
        }
        server.await.unwrap();
    }

    #[tokio::test]
    async fn falls_back_to_lrc_when_ttml_is_invalid() {
        let (base, _requests, server) = spawn_mock_server(vec![
            MockResponse::new("200 OK", search_fixture()),
            MockResponse::new("200 OK", "<tt>broken"),
            MockResponse::new("200 OK", lrc_fixture()),
        ])
        .await;
        let provider = LrcRedProvider::with_base_url(&base).unwrap();

        let answer = provider.resolve(&query()).await.unwrap().unwrap();

        assert_eq!(answer.tier, Tier::Word);
        assert_eq!(answer.track.lines.len(), 2);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn invalid_ttml_without_lrc_is_invalid() {
        let (base, _requests, server) = spawn_mock_server(vec![
            MockResponse::new("200 OK", search_fixture()),
            MockResponse::new("200 OK", "<tt>broken"),
            MockResponse::new("404 Not Found", ""),
        ])
        .await;
        let provider = LrcRedProvider::with_base_url(&base).unwrap();

        let error = provider.resolve(&query()).await.unwrap_err();

        assert!(matches!(error, ProviderError::Invalid(_)));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn both_ttml_and_lrc_missing_returns_none() {
        let (base, _requests, server) = spawn_mock_server(vec![
            MockResponse::new("200 OK", search_fixture()),
            MockResponse::new("404 Not Found", ""),
            MockResponse::new("404 Not Found", ""),
        ])
        .await;
        let provider = LrcRedProvider::with_base_url(&base).unwrap();

        assert!(provider.resolve(&query()).await.unwrap().is_none());
        server.await.unwrap();
    }

    #[tokio::test]
    async fn rejects_hits_that_fail_duration_and_confidence_checks() {
        let body = r#"{"hits":[{"isrc":"USAAA0000001","title":"Yellow","artist":"Coldplay","duration":280.0},{"isrc":"USCCC0000003","title":"Yellow Submarine","artist":"Cover Band","duration":267.0}],"next":null}"#;
        let (base, requests, server) =
            spawn_mock_server(vec![MockResponse::new("200 OK", body)]).await;
        let provider = LrcRedProvider::with_base_url(&base).unwrap();

        assert!(provider.resolve(&query()).await.unwrap().is_none());
        assert_eq!(requests.lock().unwrap().len(), 1);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn rejects_invalid_isrc_without_fetching_lyrics() {
        let body = r#"{"hits":[{"isrc":"bad/../isrc","title":"Yellow","artist":"Coldplay","duration":266.84}],"next":null}"#;
        let (base, requests, server) =
            spawn_mock_server(vec![MockResponse::new("200 OK", body)]).await;
        let provider = LrcRedProvider::with_base_url(&base).unwrap();

        assert!(provider.resolve(&query()).await.unwrap().is_none());
        assert_eq!(requests.lock().unwrap().len(), 1);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn retries_with_the_cleaned_title_when_duration_is_known() {
        let query = query_with("Bad Apple | Lyrics", "Lizz Robinett", Some(200_000));
        let hit = r#"{"hits":[{"isrc":"USAAA0000001","title":"Bad Apple","artist":"Lizz Robinett","duration":200.5}],"next":null}"#;
        let (base, requests, server) = spawn_mock_server(vec![
            MockResponse::new("200 OK", r#"{"hits":[],"next":null}"#),
            MockResponse::new("200 OK", hit),
            MockResponse::new("200 OK", ttml_fixture()),
        ])
        .await;
        let provider = LrcRedProvider::with_base_url(&base).unwrap();

        let answer = provider.resolve(&query).await.unwrap().unwrap();

        assert_eq!(answer.provider, Provider::LrcRed);
        {
            let requests = requests.lock().unwrap();
            assert_eq!(requests.len(), 3);
            assert!(requests[0].target.contains("Bad+Apple"));
            assert!(requests[0].target.contains("Lizz"));
            assert!(requests[1].target.starts_with("/search.json?q=Bad+Apple"));
            assert!(!requests[1].target.contains("Lizz"));
        }
        server.await.unwrap();
    }

    #[tokio::test]
    async fn skips_search_without_an_artist() {
        let provider = LrcRedProvider::with_base_url("http://127.0.0.1:1").unwrap();
        let query = query_with("Yellow", "", Some(267_000));

        assert!(provider.resolve(&query).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn empty_search_results_return_none() {
        let (base, requests, server) = spawn_mock_server(vec![MockResponse::new(
            "200 OK",
            r#"{"hits":[],"next":null}"#,
        )])
        .await;
        let provider = LrcRedProvider::with_base_url(&base).unwrap();

        assert!(provider.resolve(&query()).await.unwrap().is_none());
        assert_eq!(requests.lock().unwrap().len(), 1);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn missing_search_returns_none() {
        let (base, _requests, server) =
            spawn_mock_server(vec![MockResponse::new("404 Not Found", "")]).await;
        let provider = LrcRedProvider::with_base_url(&base).unwrap();

        assert!(provider.resolve(&query()).await.unwrap().is_none());
        server.await.unwrap();
    }

    #[tokio::test]
    async fn invalid_search_json_is_an_error() {
        let (base, _requests, server) =
            spawn_mock_server(vec![MockResponse::new("200 OK", r#"{"hits":"#)]).await;
        let provider = LrcRedProvider::with_base_url(&base).unwrap();

        let error = provider.resolve(&query()).await.unwrap_err();

        assert!(matches!(error, ProviderError::Invalid(_)));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn rate_limited_search_preserves_retry_after() {
        let (base, _requests, server) = spawn_mock_server(vec![
            MockResponse::new("429 Too Many Requests", "").header("Retry-After", "2"),
        ])
        .await;
        let provider = LrcRedProvider::with_base_url(&base).unwrap();

        let error = provider.resolve(&query()).await.unwrap_err();

        assert!(matches!(
            error,
            ProviderError::RateLimited {
                retry_after_ms: Some(2_000)
            }
        ));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn rate_limited_lyrics_fetch_preserves_retry_after() {
        let (base, _requests, server) = spawn_mock_server(vec![
            MockResponse::new("200 OK", search_fixture()),
            MockResponse::new("429 Too Many Requests", "").header("Retry-After", "5"),
        ])
        .await;
        let provider = LrcRedProvider::with_base_url(&base).unwrap();

        let error = provider.resolve(&query()).await.unwrap_err();

        assert!(matches!(
            error,
            ProviderError::RateLimited {
                retry_after_ms: Some(5_000)
            }
        ));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn server_error_is_unavailable() {
        let (base, _requests, server) =
            spawn_mock_server(vec![MockResponse::new("503 Service Unavailable", "")]).await;
        let provider = LrcRedProvider::with_base_url(&base).unwrap();

        let error = provider.resolve(&query()).await.unwrap_err();

        assert!(matches!(error, ProviderError::Unavailable(_)));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn cancelled_lookup_returns_cancelled() {
        let provider = LrcRedProvider::with_base_url("http://127.0.0.1:1").unwrap();
        let cancel = CancellationToken::new();
        cancel.cancel();

        let error = provider
            .resolve_with_cancel(&query(), &cancel)
            .await
            .unwrap_err();

        assert!(matches!(error, ProviderError::Cancelled));
    }

    #[tokio::test]
    async fn cancelling_while_waiting_for_a_response_returns_cancelled() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (_stream, _) = listener.accept().await.unwrap();
            tokio::time::sleep(Duration::from_secs(2)).await;
        });
        let provider = LrcRedProvider::with_base_url(&base).unwrap();
        let cancel = CancellationToken::new();
        let canceller = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            canceller.cancel();
        });

        let error = provider
            .resolve_with_cancel(&query(), &cancel)
            .await
            .unwrap_err();

        assert!(matches!(error, ProviderError::Cancelled));
        server.abort();
    }

    #[tokio::test]
    async fn search_candidates_returns_one_prehydrated_lrc_red_entry() {
        let (base, _requests, server) = spawn_mock_server(vec![
            MockResponse::new("200 OK", search_fixture()),
            MockResponse::new("200 OK", ttml_fixture()),
        ])
        .await;
        let provider = LrcRedProvider::with_base_url(&base).unwrap();
        let cancel = CancellationToken::new();

        let candidates = provider.search_candidates(&query(), &cancel).await.unwrap();

        assert_eq!(candidates.len(), 1);
        let candidate = &candidates[0];
        assert_eq!(candidate.provider, Provider::LrcRed);
        assert_eq!(candidate.source_track_id.as_deref(), Some("USAAA0000001"));
        assert_eq!(candidate.title, "Yellow");
        assert_eq!(candidate.artist.as_deref(), Some("Coldplay"));
        assert_eq!(candidate.album.as_deref(), Some("Parachutes"));
        assert_eq!(candidate.duration_ms, Some(267_000));
        assert_eq!(candidate.tier, Tier::Word);
        assert!(candidate.is_hydrated());
        server.await.unwrap();
    }

    #[test]
    fn provider_metadata_and_isrc_validation() {
        let provider = LrcRedProvider::new().unwrap();
        assert_eq!(provider.id(), Provider::LrcRed);
        assert_eq!(Provider::LrcRed.display_name(), "lrc.red");
        assert_eq!(Provider::label_for("lrcred"), "lrc.red");
        assert_eq!(Provider::Lrclib.display_name(), "lrclib");
        assert!(provider.rate_limited());
        let capabilities = provider.capabilities();
        assert!(!capabilities.supports_search);
        assert!(!capabilities.needs_hydration);
        assert_eq!(capabilities.max_candidates, 1);

        assert_eq!(
            valid_isrc(" usaaa0000001 ").as_deref(),
            Some("USAAA0000001")
        );
        assert_eq!(valid_isrc("USAAA0000001"), Some("USAAA0000001".to_string()));
        for invalid in [
            "USAAA000000",
            "USAAA00000012",
            "U1AAA0000001",
            "USAAA000000A",
            "US-AA0000001",
            "",
        ] {
            assert_eq!(valid_isrc(invalid), None, "expected {invalid:?} to fail");
        }
    }

    #[test]
    fn search_title_drops_suffixes_and_bracketed_asides() {
        assert_eq!(
            search_title("Bad Apple | Lyrics/Lyric Video [English]"),
            "Bad Apple"
        );
        assert_eq!(
            search_title("Hold the Line (Official Video)"),
            "Hold the Line"
        );
        assert_eq!(search_title("Shape of You"), "Shape of You");
        assert_eq!(search_title("(Intro)"), "");
    }

    #[tokio::test]
    #[ignore = "requires live network access to lrc.red"]
    async fn live_lrcred_resolves_yellow() {
        let provider = LrcRedProvider::new().unwrap();

        let answer = provider
            .resolve(&query())
            .await
            .unwrap()
            .expect("lrc.red should resolve Yellow by Coldplay");

        assert_eq!(answer.provider, Provider::LrcRed);
        assert_eq!(answer.track.source_provider, "lrcred");
        assert!(!answer.track.lines.is_empty());
    }
}
