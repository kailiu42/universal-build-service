use std::{fmt, time::Duration};

use anyhow::{anyhow, ensure};
use futures_util::{StreamExt, stream::FuturesUnordered};
use reqwest::{Client, StatusCode, redirect, retry};
use serde::{Deserialize, Deserializer, de, de::DeserializeOwned};
use time::OffsetDateTime;
use tokio::{
    sync::Semaphore,
    time::{Instant, sleep_until, timeout_at},
};
use ubs_backend::diagnostics::v1::{
    DaemonRole, ProbeState, RoleProbe, SchedulerQueueAge, StorageVolume,
};
use url::Url;

const STATUS_PATH: &str = "/internal/status";
const PROBE_SLOTS: usize = 16;
pub(crate) const PROBE_TIMEOUT: Duration = Duration::from_secs(1);
// Leave room for a short retry and semaphore wait without extending worker reads.
const COMPONENT_ROUND_TIMEOUT: Duration = Duration::from_secs(5);
const COMPONENT_ATTEMPT_TIMEOUT: Duration = Duration::from_secs(3);
const COMPONENT_RETRY_DELAY: Duration = Duration::from_millis(100);
const COMPONENT_RETRY_TIMEOUT: Duration = Duration::from_secs(1);
const MAX_BODY: usize = 64 * 1024;
const MAX_HEADER: usize = 1024;
const SCHEDULER_QUEUE_AGE: &str = "ubs-scheduler-queue-age";
const STORAGE_VOLUME: &str = "ubs-storage-volume";

#[derive(Clone, Copy)]
enum ProbePolicy {
    Components,
    Diagnostics,
}

/// A fixed set of management targets and the resources shared by their probes.
pub(crate) struct Probes {
    targets: Vec<Target>,
    client: Client,
    slots: Semaphore,
}

impl Probes {
    /// Validates startup configuration and creates a client dedicated to status probes.
    pub(crate) fn new(config: &str) -> anyhow::Result<Self> {
        let configured: Vec<ConfigEntry> = serde_json::from_str(config).map_err(|error| {
            anyhow!(
                "invalid component target configuration at line {}, column {}",
                error.line(),
                error.column()
            )
        })?;
        let mut targets = Vec::with_capacity(configured.len());
        for (index, ConfigEntry(config)) in configured.into_iter().enumerate() {
            let entry = index + 1;
            ensure!(
                config.role.matches_id(&config.id),
                "invalid id for component target {entry}: expected its role followed by a positive decimal number without leading zeros"
            );
            let endpoint = status_endpoint(&config.origin).ok_or_else(|| {
                anyhow!("component target {entry} must specify a bare HTTP(S) origin")
            })?;
            targets.push(Target {
                id: config.id,
                role: config.role,
                endpoint,
            });
        }
        targets.sort_unstable_by(|left, right| left.id.cmp(&right.id));
        ensure!(
            !targets.windows(2).any(|pair| pair[0].id == pair[1].id),
            "duplicate component target id"
        );

        let client = Client::builder()
            .no_proxy()
            .redirect(redirect::Policy::none())
            .retry(retry::never())
            .build()
            .map_err(|_| anyhow!("could not build the component probe client"))?;
        Ok(Self {
            targets,
            client,
            slots: Semaphore::new(PROBE_SLOTS),
        })
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.targets.is_empty()
    }

    /// Returns one slot per target in ID order, including any results already completed at the deadline.
    pub(crate) async fn collect(&self) -> Vec<(&Target, Result<Report, ProbeFailure>)> {
        self.collect_by(
            Instant::now() + COMPONENT_ROUND_TIMEOUT,
            ProbePolicy::Components,
            |_| true,
        )
        .await
    }

    /// The predicate selects among configured targets, never caller-supplied origins.
    pub(crate) async fn collect_matching(
        &self,
        deadline: Instant,
        matches: impl Fn(&Target) -> bool,
    ) -> Vec<(&Target, Result<Report, ProbeFailure>)> {
        self.collect_by(deadline, ProbePolicy::Diagnostics, matches)
            .await
    }

    async fn collect_by(
        &self,
        deadline: Instant,
        policy: ProbePolicy,
        matches: impl Fn(&Target) -> bool,
    ) -> Vec<(&Target, Result<Report, ProbeFailure>)> {
        let mut results: Vec<_> = self
            .targets
            .iter()
            .filter(|target| matches(target))
            .map(|target| (target, Err(ProbeFailure::Timeout)))
            .collect();
        let mut pending: FuturesUnordered<_> =
            results
                .iter()
                .map(|&(target, _)| target)
                .enumerate()
                .map(|(index, target)| async move {
                    (index, self.probe_by(target, deadline, policy).await)
                })
                .collect();

        // Store each result immediately; cancellation only discards unfinished probes.
        let _ = timeout_at(deadline, async {
            while let Some((index, result)) = pending.next().await {
                results[index].1 = result;
            }
        })
        .await;
        results
    }

    async fn probe_by(
        &self,
        target: &Target,
        deadline: Instant,
        policy: ProbePolicy,
    ) -> Result<Report, ProbeFailure> {
        let _permit = self
            .slots
            .acquire()
            .await
            .expect("probe slots are never closed");
        let attempt_timeout = match policy {
            ProbePolicy::Components => COMPONENT_ATTEMPT_TIMEOUT,
            ProbePolicy::Diagnostics => PROBE_TIMEOUT,
        };
        let first = self.attempt(target, deadline, attempt_timeout).await;
        if let (ProbePolicy::Components, Err(AttemptFailure::Transient(_))) = (policy, &first) {
            let retry_at = Instant::now() + COMPONENT_RETRY_DELAY;
            if retry_at < deadline {
                sleep_until(retry_at).await;
                return self
                    .attempt(target, deadline, COMPONENT_RETRY_TIMEOUT)
                    .await
                    .map_err(AttemptFailure::reason);
            }
        }
        first.map_err(AttemptFailure::reason)
    }

    async fn attempt(
        &self,
        target: &Target,
        deadline: Instant,
        budget: Duration,
    ) -> Result<Report, AttemptFailure> {
        let started = Instant::now();
        let timed_out = AttemptFailure::Transient(ProbeFailure::Timeout);
        if started >= deadline {
            return Err(timed_out);
        }
        let cutoff = deadline.min(started + budget);
        let result = timeout_at(cutoff, self.probe(target)).await;
        match result {
            Ok(result) if Instant::now() < cutoff => result,
            _ => Err(timed_out),
        }
    }

    async fn probe(&self, target: &Target) -> Result<Report, AttemptFailure> {
        let mut response = self
            .client
            .get(target.endpoint.clone())
            .send()
            .await
            .map_err(AttemptFailure::transport)?;
        let status = response.status();
        if !status.is_success() {
            return Err(AttemptFailure::http(status));
        }
        let length = response.content_length().unwrap_or_default();
        if length > MAX_BODY as u64 {
            return Err(AttemptFailure::INVALID_RESPONSE);
        }
        let headers = response.headers();
        let role = target.daemon_role();
        let queue_age = (role == Some(DaemonRole::Scheduler))
            .then(|| diagnostic_header(headers, SCHEDULER_QUEUE_AGE))
            .flatten();
        let volume = if matches!(role, Some(DaemonRole::Srcstore | DaemonRole::Repostore)) {
            diagnostic_header::<StorageVolume>(headers, STORAGE_VOLUME)
                .filter(|volume| Some(volume.role) == role)
        } else {
            None
        };
        let mut body = Vec::with_capacity(length as usize);
        while let Some(chunk) = response.chunk().await.map_err(AttemptFailure::transport)? {
            if chunk.len() > MAX_BODY - body.len() {
                return Err(AttemptFailure::INVALID_RESPONSE);
            }
            body.extend_from_slice(&chunk);
        }
        let mut report: Report =
            serde_json::from_slice(&body).map_err(|_| AttemptFailure::INVALID_RESPONSE)?;
        if report.attributed_to(target) {
            report.diagnostic_observed_at = Some(OffsetDateTime::now_utc());
            report.scheduler_queue_age = queue_age;
            report.storage_volume = volume;
        }
        Ok(report)
    }
}

fn diagnostic_header<T: DeserializeOwned>(
    headers: &reqwest::header::HeaderMap,
    name: &str,
) -> Option<T> {
    let values = headers.get_all(name);
    let mut values = values.iter();
    let value = values.next()?.as_bytes();
    if value.len() > MAX_HEADER || values.next().is_some() {
        return None;
    }
    serde_json::from_slice(value).ok()
}

// A literal authority check prevents URL normalization from hiding credentials or paths.
fn status_endpoint(origin: &str) -> Option<Url> {
    let (_, authority) = origin.split_once("://")?;
    let authority = authority.strip_suffix('/').unwrap_or(authority);
    if authority.is_empty()
        || authority.ends_with(':')
        || authority.contains(['/', '\\', '@', '?', '#'])
        || origin.bytes().any(|b| b.is_ascii_control() || b == b' ')
    {
        return None;
    }
    let mut endpoint = Url::parse(origin).ok()?;
    if !matches!(endpoint.scheme(), "http" | "https") || !endpoint.has_host() {
        return None;
    }
    endpoint.set_path(STATUS_PATH);
    Some(endpoint)
}

#[derive(Deserialize)]
#[serde(transparent)]
struct ConfigEntry(#[serde(deserialize_with = "deserialize_target")] TargetConfig);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TargetConfig {
    id: String,
    role: Role,
    origin: String,
}

fn deserialize_target<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<TargetConfig, D::Error> {
    struct TargetVisitor;

    impl<'de> de::Visitor<'de> for TargetVisitor {
        type Value = TargetConfig;

        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("a component target object")
        }

        fn visit_map<M: de::MapAccess<'de>>(self, map: M) -> Result<Self::Value, M::Error> {
            TargetConfig::deserialize(de::value::MapAccessDeserializer::new(map))
        }
    }

    // The derived struct visitor also accepts a positional sequence, which is not config syntax.
    deserializer.deserialize_map(TargetVisitor)
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Role {
    Srcstore,
    Repostore,
    Publisher,
    Scheduler,
    Dispatcher,
    Signer,
    ServiceRunner,
    ServiceRunnerProxy,
}

impl Role {
    fn slug(self) -> &'static str {
        match self {
            Self::Srcstore => "srcstore",
            Self::Repostore => "repostore",
            Self::Publisher => "publisher",
            Self::Scheduler => "scheduler",
            Self::Dispatcher => "dispatcher",
            Self::Signer => "signer",
            Self::ServiceRunner => "service-runner",
            Self::ServiceRunnerProxy => "service-runner-proxy",
        }
    }

    fn matches_id(self, id: &str) -> bool {
        id.rsplit_once('-').is_some_and(|(prefix, number)| {
            prefix == self.slug()
                && matches!(number.as_bytes().first(), Some(b'1'..=b'9'))
                && number.bytes().all(|digit| digit.is_ascii_digit())
        })
    }

    fn name(self) -> &'static str {
        match self {
            Self::Srcstore => "Source Store",
            Self::Repostore => "Repository Store",
            Self::Publisher => "Publisher",
            Self::Scheduler => "Scheduler",
            Self::Dispatcher => "Dispatcher",
            Self::Signer => "Signer",
            Self::ServiceRunner => "Service Runner",
            Self::ServiceRunnerProxy => "Service Runner Proxy",
        }
    }
}

/// A configured component; its endpoint is private to the probe client.
pub(crate) struct Target {
    pub(crate) id: String,
    role: Role,
    endpoint: Url,
}

impl Target {
    pub(crate) fn name(&self) -> &'static str {
        self.role.name()
    }

    pub(crate) fn daemon_role(&self) -> Option<DaemonRole> {
        match self.role {
            Role::Srcstore => Some(DaemonRole::Srcstore),
            Role::Repostore => Some(DaemonRole::Repostore),
            Role::Publisher => Some(DaemonRole::Publisher),
            Role::Scheduler => Some(DaemonRole::Scheduler),
            Role::Dispatcher => Some(DaemonRole::Dispatcher),
            Role::Signer => Some(DaemonRole::Signer),
            Role::ServiceRunner | Role::ServiceRunnerProxy => None,
        }
    }
}

/// The status fields consumed from the private telemetry endpoint.
#[derive(Debug, Deserialize)]
pub(crate) struct Report {
    // Legacy UI status does not depend on the reported name.
    name: Option<serde_json::Value>,
    pub(crate) status: ProbeStatus,
    pub(crate) version: Option<String>,
    pub(crate) git_commit: Option<String>,
    #[serde(default)]
    pub(crate) crates: Vec<ReportedCrate>,
    #[serde(skip)]
    diagnostic_observed_at: Option<OffsetDateTime>,
    #[serde(skip)]
    pub(crate) scheduler_queue_age: Option<SchedulerQueueAge>,
    #[serde(skip)]
    pub(crate) storage_volume: Option<StorageVolume>,
}

impl Report {
    fn attributed_to(&self, target: &Target) -> bool {
        target.daemon_role().is_some()
            && self.name.as_ref().and_then(serde_json::Value::as_str) == Some(target.role.slug())
    }

    pub(crate) fn role_probe(role: DaemonRole, report: Option<&Self>) -> RoleProbe<'_> {
        let attributed =
            report.and_then(|report| report.diagnostic_observed_at.map(|when| (report, when)));
        RoleProbe {
            role,
            state: match attributed.map(|(report, _)| report.status) {
                Some(ProbeStatus::Healthy) => ProbeState::Healthy,
                Some(ProbeStatus::Degraded) => ProbeState::Degraded,
                None => ProbeState::Unavailable,
            },
            observed_at: attributed.map(|(_, time)| time),
            version: attributed.and_then(|(report, _)| report.version.as_deref()),
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum ProbeStatus {
    Healthy,
    Degraded,
}

#[derive(Debug, Deserialize)]
pub(crate) struct ReportedCrate {
    pub(crate) name: String,
    pub(crate) version: String,
}

/// Coarse failure categories that never carry upstream URLs or messages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ProbeFailure {
    Timeout,
    Unavailable,
    InvalidResponse,
}

enum AttemptFailure {
    Transient(ProbeFailure),
    Permanent(ProbeFailure),
}

impl AttemptFailure {
    const INVALID_RESPONSE: Self = Self::Permanent(ProbeFailure::InvalidResponse);

    fn reason(self) -> ProbeFailure {
        match self {
            Self::Transient(reason) | Self::Permanent(reason) => reason,
        }
    }

    fn http(status: StatusCode) -> Self {
        match status {
            StatusCode::BAD_GATEWAY
            | StatusCode::SERVICE_UNAVAILABLE
            | StatusCode::GATEWAY_TIMEOUT => Self::Transient(ProbeFailure::Unavailable),
            _ => Self::Permanent(ProbeFailure::Unavailable),
        }
    }

    fn transport(error: reqwest::Error) -> Self {
        if error.is_timeout() {
            Self::Transient(ProbeFailure::Timeout)
        } else {
            Self::Transient(ProbeFailure::Unavailable)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_config_entries_that_are_not_strict_objects() {
        for config in [
            r#"[["srcstore-1","srcstore","http://component"]]"#,
            r#"[{"id":"srcstore-1","role":"srcstore","origin":"http://component","path":"/"}]"#,
            r#"[{"id":"srcstore-1","role":"srcstore","origin":"http://component","origin":"http://other"}]"#,
            r#"[{"id":"api-1","role":"api","origin":"http://component"}]"#,
            r#"[{"id":"srcstore-1","role":"srcstore","origin":"http://one"},{"id":"srcstore-1","role":"srcstore","origin":"http://two"}]"#,
        ] {
            assert!(Probes::new(config).is_err(), "accepted {config}");
        }
    }

    #[test]
    fn rejects_ids_that_do_not_have_a_canonical_positive_index_for_the_role() {
        for id in [
            "srcstore-1",
            "service-runner-0",
            "service-runner-01",
            "service-runner-１",
            "service-runner-+1",
            "service-runner--1",
            "service-runner-proxy-1",
        ] {
            let config =
                format!(r#"[{{"id":"{id}","role":"service-runner","origin":"http://component"}}]"#);
            assert!(Probes::new(&config).is_err(), "accepted {id}");
        }
    }

    #[test]
    fn rejects_origins_with_components_other_than_scheme_and_authority() {
        for origin in [
            "https://user:password@component",
            "https://@component",
            "https://component/path",
            "https://component/%2e/",
            "https://component?",
            "https://component#",
            "https:///component",
            "https://component\\",
            "https://compo\tnent",
            "file://component",
        ] {
            let config = serde_json::json!([
                {"id": "srcstore-1", "role": "srcstore", "origin": origin}
            ]);
            assert!(
                Probes::new(&config.to_string()).is_err(),
                "accepted {origin}"
            );
        }
    }

    #[test]
    fn sorts_configured_ids_lexicographically() {
        let probes = Probes::new(
            r#"[
                {"id":"srcstore-2","role":"srcstore","origin":"http://component:9490"},
                {"id":"srcstore-10","role":"srcstore","origin":"https://[::1]/"}
            ]"#,
        )
        .unwrap();
        let ids: Vec<_> = probes
            .targets
            .iter()
            .map(|target| target.id.as_str())
            .collect();
        assert_eq!(ids, ["srcstore-10", "srcstore-2"]);
    }

    #[test]
    fn diagnostic_probe_requires_the_exact_configured_daemon_name() {
        let probes =
            Probes::new(r#"[{"id":"scheduler-1","role":"scheduler","origin":"http://component"}]"#)
                .unwrap();
        for (name, expected) in [
            (serde_json::Value::Null, false),
            ("dispatcher".into(), false),
            ("Scheduler".into(), false),
            ("scheduler".into(), true),
        ] {
            let report: Report =
                serde_json::from_value(serde_json::json!({"name":name,"status":"healthy"}))
                    .unwrap();
            assert_eq!(report.attributed_to(&probes.targets[0]), expected);
        }
    }

    #[tokio::test]
    async fn diagnostic_probes_do_not_retry_unavailable_targets() {
        use wiremock::{Mock, MockServer, ResponseTemplate, matchers};

        let server = MockServer::start().await;
        Mock::given(matchers::method("GET"))
            .and(matchers::path(STATUS_PATH))
            .respond_with(ResponseTemplate::new(503))
            .expect(1)
            .mount(&server)
            .await;
        let config = serde_json::json!([
            {"id": "dispatcher-1", "role": "dispatcher", "origin": server.uri()}
        ]);
        let probes = Probes::new(&config.to_string()).unwrap();
        let results = probes
            .collect_matching(Instant::now() + PROBE_TIMEOUT, |_| true)
            .await;
        assert_eq!(
            results[0].1.as_ref().unwrap_err(),
            &ProbeFailure::Unavailable
        );
    }

    #[test]
    fn diagnostic_header_rejects_invalid_oversized_and_repeated_values() {
        use reqwest::header::{HeaderMap, HeaderValue};

        let mut headers = HeaderMap::new();
        let sample = r#"{"arch":"x86_64","epoch":1,"observed_at_unix_seconds":2,"oldest_queued_age_seconds":3}"#;
        headers.insert(SCHEDULER_QUEUE_AGE, HeaderValue::from_static(sample));
        assert_eq!(
            diagnostic_header::<SchedulerQueueAge>(&headers, SCHEDULER_QUEUE_AGE)
                .unwrap()
                .oldest_queued_age_seconds,
            Some(3)
        );
        headers.append(SCHEDULER_QUEUE_AGE, HeaderValue::from_static(sample));
        assert!(diagnostic_header::<SchedulerQueueAge>(&headers, SCHEDULER_QUEUE_AGE).is_none());
        headers.insert(
            SCHEDULER_QUEUE_AGE,
            HeaderValue::from_str(&format!("{sample}{:>MAX_HEADER$}", "")).unwrap(),
        );
        assert!(diagnostic_header::<SchedulerQueueAge>(&headers, SCHEDULER_QUEUE_AGE).is_none());
        headers.insert(SCHEDULER_QUEUE_AGE, HeaderValue::from_static("{broken"));
        assert!(diagnostic_header::<SchedulerQueueAge>(&headers, SCHEDULER_QUEUE_AGE).is_none());
    }
}
