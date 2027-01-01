use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use ipnet::IpNet;
use serde::Deserialize;
use sha2::{Digest as _, Sha256};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use url::Url;
use uuid::Uuid;

use super::{Authority, Error};

const TOKEN_BYTES: usize = 32;
const MAX_SESSIONS: usize = 1024;
type Routes = HashMap<(String, u16), Option<Vec<IpNet>>>;

pub(crate) struct SessionSpec {
    pub(crate) tunnels: Vec<Url>,
    pub(crate) private_origins: Vec<PrivateOrigin>,
    pub(crate) lifetime: Duration,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PrivateOrigin {
    pub(crate) origin: Url,
    pub(crate) cidrs: Vec<IpNet>,
    pub(crate) ca_bundle: String,
}

pub(crate) struct SessionGrant {
    pub(crate) id: String,
    pub(crate) token: String,
}

#[derive(Clone, Default)]
pub(crate) struct Sessions {
    entries: Arc<Mutex<HashMap<[u8; TOKEN_BYTES], Arc<Session>>>>,
}

impl Sessions {
    pub(crate) fn create(&self, spec: SessionSpec) -> Result<SessionGrant, Error> {
        let deadline = Instant::now()
            .checked_add(spec.lifetime)
            .filter(|_| !spec.lifetime.is_zero())
            .ok_or(Error::InvalidSession)?;
        let mut routes = Routes::new();
        for url in spec.tunnels {
            let authority = Authority::from_url(&url)?;
            routes.insert((authority.host.to_ascii_lowercase(), authority.port), None);
        }
        if routes.is_empty() {
            return Err(Error::EmptyAllowlist);
        }
        for entry in spec.private_origins {
            let authority = Authority::from_url(&entry.origin)?;
            let route = routes
                .get_mut(&(authority.host.to_ascii_lowercase(), authority.port))
                .ok_or(Error::InvalidSession)?;
            if route.is_some() || entry.cidrs.is_empty() || entry.ca_bundle.trim().is_empty() {
                return Err(Error::InvalidSession);
            }
            *route = Some(entry.cidrs);
        }
        #[expect(deprecated, reason = "Explicitly select the workspace's ring provider")]
        let provider = rustls::crypto::ring::default_provider();
        let mut random = [0; TOKEN_BYTES];
        provider
            .secure_random
            .fill(&mut random)
            .map_err(|_| Error::SessionTls)?;
        let token = hex::encode(random);
        let hash = Sha256::digest(token.as_bytes()).into();
        let id = Uuid::new_v4().to_string();
        let mut entries = self.entries.lock().expect("session registry lock poisoned");
        Self::expire(&mut entries);
        if entries.len() >= MAX_SESSIONS || deadline <= Instant::now() {
            return Err(Error::InvalidSession);
        }
        let std::collections::hash_map::Entry::Vacant(entry) = entries.entry(hash) else {
            return Err(Error::SessionTls);
        };
        entry.insert(Arc::new(Session {
            id: id.clone(),
            deadline,
            revoked: CancellationToken::new(),
            routes,
        }));
        Ok(SessionGrant { id, token })
    }

    pub(crate) fn revoke(&self, id: &str) {
        if let Some((_, session)) = self
            .entries
            .lock()
            .expect("session registry lock poisoned")
            .extract_if(|_, session| session.id == id)
            .next()
        {
            session.revoked.cancel();
        }
    }

    pub(super) fn lookup(&self, header: &str) -> Option<Arc<Session>> {
        let (scheme, token) = header.split_once(' ')?;
        let mut decoded = [0; 4 + TOKEN_BYTES * 2];
        if !scheme.eq_ignore_ascii_case("basic")
            || STANDARD.decode_slice(token, &mut decoded).ok()? != decoded.len()
        {
            return None;
        }
        let hash: [u8; TOKEN_BYTES] = Sha256::digest(decoded.strip_prefix(b"ubs:")?).into();
        let entries = self.entries.lock().expect("session registry lock poisoned");
        let session = entries.get(&hash)?;
        (session.deadline > Instant::now() && !session.revoked.is_cancelled())
            .then(|| Arc::clone(session))
    }

    pub(super) fn reap(&self) {
        Self::expire(&mut self.entries.lock().expect("session registry lock poisoned"));
    }

    fn expire(entries: &mut HashMap<[u8; TOKEN_BYTES], Arc<Session>>) {
        let now = Instant::now();
        entries.retain(|_, session| session.deadline > now);
    }
}

pub(super) struct Session {
    id: String,
    deadline: Instant,
    revoked: CancellationToken,
    routes: Routes,
}

impl Session {
    pub(super) fn route(&self, authority: Authority<'_>) -> Option<&Option<Vec<IpNet>>> {
        self.routes
            .iter()
            .find_map(|((host, port), route)| authority.matches(host, *port).then_some(route))
    }

    pub(super) async fn ended(&self) {
        tokio::select! {
            () = self.revoked.cancelled() => {},
            () = tokio::time::sleep_until(self.deadline) => {},
        }
    }
}
