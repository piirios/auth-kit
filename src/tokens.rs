//! Jetons que Rauthy donne aux programmes, comme Claude, qui ne passent pas la page de connexion.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use axum::extract::{FromRequestParts, Request, State};
use axum::http::header::{AUTHORIZATION, WWW_AUTHENTICATE};
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri};
use axum::middleware::{Next, from_fn_with_state};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use jsonwebtoken::jwk::JwkSet;
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode, decode_header};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::json;
use tokio::sync::Mutex;

use crate::User;

/// claude.ai et ses applications. Les connecteurs ajoutés là servent aussi dans Claude Code.
pub const CLAUDE: &str = "https://claude.ai/oauth/mcp-oauth-client-metadata";
/// Claude Code relié en direct. Le jeton arrive sur `localhost` : un autre programme du même
/// ordinateur peut donc se faire passer pour lui.
pub const CLAUDE_CODE: &str = "https://claude.ai/oauth/claude-code-client-metadata";

/// Au-delà, les clés sont relues, pour oublier celles que Rauthy a retirées.
const KEYS_AGE: Duration = Duration::from_secs(3600);
/// Entre deux lectures : un visiteur peut inventer des noms de clé.
const PAUSE: Duration = Duration::from_secs(10);
const TIMEOUT: Duration = Duration::from_secs(5);
/// Ce que le programme demande à Rauthy : de quoi remplir [`User`].
const SCOPES: [&str; 4] = ["openid", "email", "profile", "groups"];

/// Ouvre des routes aux programmes qui présentent un jeton de Rauthy.
#[derive(Clone)]
pub struct Tokens(Arc<Inner>);

struct Inner {
    resource: String,
    issuer: String,
    clients: Vec<String>,
    /// Chemin de la fiche qui dit où se connecter.
    card: String,
    /// En-tête de refus, qui donne l'adresse de cette fiche.
    challenge: HeaderValue,
    http: reqwest::Client,
    keys: Mutex<Keys>,
}

#[derive(Default)]
struct Keys {
    known: HashMap<String, (Algorithm, DecodingKey)>,
    read: Option<Instant>,
    tried: Option<Instant>,
}

#[derive(Deserialize)]
struct Claims {
    sub: String,
    /// Programme à qui le jeton a été donné.
    azp: String,
    /// `Bearer`, ou `DPoP` pour un jeton lié à une clé, que cette bibliothèque ne vérifie pas.
    typ: String,
    #[serde(default)]
    email: String,
    #[serde(default)]
    groups: Vec<String>,
}

enum Refusal {
    /// Absent, faux, périmé, ou fait pour une autre app ou un autre programme (401).
    Token,
    /// Les clés de Rauthy ne sont pas lisibles : le jeton est peut-être bon (503).
    Keys,
}

impl Tokens {
    /// `resource` est l'adresse protégée, telle qu'on la donne au programme. `issuer` est celle de
    /// Rauthy, avec `/auth/v1/`. `clients` liste les identifiants des programmes acceptés.
    pub fn new(resource: &str, issuer: &str, clients: &[&str]) -> Result<Self> {
        let uri: Uri = resource.parse().context("adresse protégée invalide")?;
        let (Some(scheme), Some(host)) = (uri.scheme_str(), uri.authority()) else {
            anyhow::bail!("adresse protégée incomplète : {resource}");
        };
        ensure!(uri.query().is_none(), "adresse protégée avec des paramètres : {resource}");
        ensure!(!clients.is_empty(), "aucun programme accepté");
        let card = format!("/.well-known/oauth-protected-resource{}", uri.path().trim_end_matches('/'));
        let challenge = format!("Bearer resource_metadata=\"{scheme}://{host}{card}\"").parse()?;
        Ok(Self(Arc::new(Inner {
            resource: resource.into(),
            issuer: issuer.into(),
            clients: clients.iter().map(ToString::to_string).collect(),
            card,
            challenge,
            http: reqwest::Client::builder().timeout(TIMEOUT).build()?,
            keys: Mutex::default(),
        })))
    }

    /// Ferme les routes de `router` à qui n'a ni jeton valable ni compte, et ajoute la fiche
    /// publique qui dit où se connecter.
    pub fn protect(self, router: Router) -> Router {
        let card = Json(json!({
            "resource": self.0.resource,
            "authorization_servers": [self.0.issuer],
            "scopes_supported": SCOPES,
            "bearer_methods_supported": ["header"],
        }));
        let path = self.0.card.clone();
        router.route_layer(from_fn_with_state(self, check)).route(&path, get(async move || card))
    }

    async fn user(&self, token: &str) -> Result<User, Refusal> {
        let header = decode_header(token).map_err(|_| Refusal::Token)?;
        // Un jeton d'identité ne donne pas d'accès (RFC 9068).
        if !header.typ.is_some_and(|typ| typ.eq_ignore_ascii_case("at+jwt")) {
            return Err(Refusal::Token);
        }
        // L'algorithme vient de la clé publiée, jamais du jeton.
        let (algorithm, key) = self.key(&header.kid.ok_or(Refusal::Token)?).await?;
        let mut rules = Validation::new(algorithm);
        rules.set_audience(&[&self.0.resource]);
        rules.set_issuer(&[&self.0.issuer]);
        rules.set_required_spec_claims(&["exp", "iss", "aud", "sub"]);
        rules.validate_nbf = true;
        let claims = decode::<Claims>(token, &key, &rules).map_err(|error| {
            tracing::info!("jeton refusé : {error}");
            Refusal::Token
        })?;
        let Claims { sub, azp, typ, email, groups } = claims.claims;
        if typ != "Bearer" || !self.0.clients.contains(&azp) {
            tracing::warn!("jeton refusé, donné à {azp}");
            return Err(Refusal::Token);
        }
        Ok(User { id: sub, email, groups })
    }

    async fn key(&self, id: &str) -> Result<(Algorithm, DecodingKey), Refusal> {
        let mut keys = self.0.keys.lock().await;
        let old = |date: Option<Instant>, age| date.is_none_or(|date| date.elapsed() > age);
        let wanted = !keys.known.contains_key(id) || old(keys.read, KEYS_AGE);
        if wanted && old(keys.tried, PAUSE) {
            keys.tried = Some(Instant::now());
            match self.read_keys().await {
                Ok(known) => {
                    keys.known = known;
                    keys.read = keys.tried;
                }
                // Les clés déjà lues servent encore pendant une panne de Rauthy.
                Err(error) => tracing::warn!("clés de Rauthy illisibles : {error:#}"),
            }
        }
        match keys.known.get(id) {
            Some(key) => Ok(key.clone()),
            None if keys.known.is_empty() => Err(Refusal::Keys),
            None => Err(Refusal::Token),
        }
    }

    async fn read_keys(&self) -> Result<HashMap<String, (Algorithm, DecodingKey)>> {
        #[derive(Deserialize)]
        struct Discovery {
            jwks_uri: String,
        }
        let base = self.0.issuer.trim_end_matches('/');
        let discovery: Discovery = self.read(&format!("{base}/.well-known/openid-configuration")).await?;
        let set: JwkSet = self.read(&discovery.jwks_uri).await?;
        let known: HashMap<_, _> = set
            .keys
            .iter()
            .filter_map(|jwk| {
                let algorithm = Algorithm::try_from(jwk.common.key_algorithm?).ok()?;
                Some((jwk.common.key_id.clone()?, (algorithm, DecodingKey::from_jwk(jwk).ok()?)))
            })
            .collect();
        ensure!(!known.is_empty(), "aucune clé utilisable");
        Ok(known)
    }

    async fn read<T: DeserializeOwned>(&self, url: &str) -> Result<T> {
        let answer = self.0.http.get(url).send().await?.error_for_status()?;
        answer.json().await.with_context(|| format!("réponse inattendue de {url}"))
    }
}

fn bearer(headers: &HeaderMap) -> Option<&str> {
    let (scheme, token) = headers.get(AUTHORIZATION)?.to_str().ok()?.split_once(' ')?;
    scheme.eq_ignore_ascii_case("bearer").then(|| token.trim())
}

async fn check(State(tokens): State<Tokens>, request: Request, next: Next) -> Response {
    let (mut parts, body) = request.into_parts();
    let user = match bearer(&parts.headers) {
        Some(token) => tokens.user(token).await,
        None => <User as FromRequestParts<()>>::from_request_parts(&mut parts, &())
            .await
            .map_err(|_| Refusal::Token),
    };
    match user {
        Ok(user) => {
            parts.extensions.insert(user);
            next.run(Request::from_parts(parts, body)).await
        }
        Err(Refusal::Token) => {
            let challenge = [(WWW_AUTHENTICATE, tokens.0.challenge.clone())];
            (challenge, crate::Denied::NoUser).into_response()
        }
        Err(Refusal::Keys) => {
            (StatusCode::SERVICE_UNAVAILABLE, Json(json!({ "error": "unavailable" }))).into_response()
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    use axum::body::{Body, to_bytes};
    use axum::middleware::from_extractor;
    use jsonwebtoken::jwk::Jwk;
    use jsonwebtoken::{EncodingKey, Header, encode};
    use serde_json::Value;
    use tokio::net::TcpListener;
    use tower::ServiceExt;

    use super::*;

    const RESOURCE: &str = "https://app.exemple.fr/mcp";

    /// Clé Ed25519 d'essai, tirée de `seed`.
    fn key(seed: u8) -> EncodingKey {
        let mut der = b"\x30\x2e\x02\x01\x00\x30\x05\x06\x03\x2b\x65\x70\x04\x22\x04\x20".to_vec();
        der.extend([seed; 32]);
        EncodingKey::from_ed_der(&der)
    }

    /// Faux Rauthy : publie la clé 1 sous le nom « a » et compte les lectures.
    async fn issuer() -> (String, Arc<AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let issuer = format!("http://{}/auth/v1/", listener.local_addr().unwrap());
        let mut jwk =
            serde_json::to_value(Jwk::from_encoding_key(&key(1), Algorithm::EdDSA).unwrap()).unwrap();
        jwk["kid"] = "a".into();
        jwk["alg"] = "EdDSA".into();
        // Une clé d'un genre inconnu ne doit pas gêner les autres.
        let keys = json!({ "keys": [{ "kty": "AKP", "alg": "ML-DSA-65", "kid": "z", "pub": "AA" }, jwk] });
        let discovery = json!({ "jwks_uri": format!("{issuer}oidc/certs") });
        let reads = Arc::new(AtomicUsize::new(0));
        let count = reads.clone();
        let app = Router::new()
            .route("/auth/v1/.well-known/openid-configuration", get(async move || Json(discovery)))
            .route(
                "/auth/v1/oidc/certs",
                get(async move || {
                    count.fetch_add(1, Ordering::Relaxed);
                    Json(keys)
                }),
            );
        tokio::spawn(async move { axum::serve(listener, app).await });
        (issuer, reads)
    }

    fn now() -> u64 {
        SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs()
    }

    fn claims(issuer: &str) -> Value {
        json!({
            "iss": issuer, "aud": [CLAUDE, RESOURCE], "sub": "u1", "azp": CLAUDE, "typ": "Bearer",
            "nbf": now() - 5, "exp": now() + 600, "email": "chloé@exemple.fr", "groups": ["famille"],
        })
    }

    fn sign(claims: &Value, kid: &str, typ: &str, seed: u8) -> String {
        let mut header = Header::new(Algorithm::EdDSA);
        header.kid = Some(kid.into());
        header.typ = Some(typ.into());
        encode(&header, claims, &key(seed)).unwrap()
    }

    fn app(issuer: &str) -> Router {
        let routes = Router::new()
            .route("/mcp", get(async |user: User| Json(user)))
            .route_layer(from_extractor::<User>());
        Tokens::new(RESOURCE, issuer, &[CLAUDE]).unwrap().protect(routes)
    }

    async fn call(app: &Router, path: &str, header: Option<(&str, &str)>) -> (StatusCode, HeaderMap, Value) {
        let mut request = Request::builder().uri(path);
        if let Some((name, value)) = header {
            request = request.header(name, value);
        }
        let answer = app.clone().oneshot(request.body(Body::empty()).unwrap()).await.unwrap();
        let (parts, body) = answer.into_parts();
        let body = to_bytes(body, 10_000).await.unwrap();
        (parts.status, parts.headers, serde_json::from_slice(&body).unwrap_or_default())
    }

    async fn status(app: &Router, token: &str) -> StatusCode {
        call(app, "/mcp", Some(("authorization", &format!("Bearer {token}")))).await.0
    }

    #[tokio::test]
    async fn a_good_token_gives_its_user() {
        let (issuer, reads) = issuer().await;
        let app = app(&issuer);
        let token = format!("bearer {}", sign(&claims(&issuer), "a", "at+jwt", 1));
        for _ in 0..2 {
            let (status, _, user) = call(&app, "/mcp", Some(("authorization", &token))).await;
            assert_eq!(status, 200);
            assert_eq!(user, json!({ "id": "u1", "email": "chloé@exemple.fr", "groups": ["famille"] }));
        }
        assert_eq!(reads.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn a_refusal_says_where_to_log_in() {
        let app = app("https://auth.exemple.fr/auth/v1/");
        let (status, headers, body) = call(&app, "/mcp", None).await;
        assert_eq!((status, body), (StatusCode::UNAUTHORIZED, json!({ "error": "unauthorized" })));
        let card = "/.well-known/oauth-protected-resource/mcp";
        assert_eq!(
            headers["www-authenticate"],
            format!("Bearer resource_metadata=\"https://app.exemple.fr{card}\"")
        );
        let (status, _, body) = call(&app, card, None).await;
        assert_eq!(status, 200);
        assert_eq!(body["resource"], RESOURCE);
        assert_eq!(body["authorization_servers"], json!(["https://auth.exemple.fr/auth/v1/"]));
    }

    #[tokio::test]
    async fn other_tokens_are_refused() {
        let (issuer, reads) = issuer().await;
        let app = app(&issuer);
        for (name, value) in [
            ("aud", json!("https://autre.exemple.fr/mcp")),
            ("aud", json!(CLAUDE)),
            ("iss", json!("https://pirate.exemple.com/")),
            ("azp", json!("https://pirate.exemple.com/client.json")),
            ("azp", json!(CLAUDE_CODE)),
            ("typ", json!("DPoP")),
            ("exp", json!(now() - 120)),
            ("nbf", json!(now() + 120)),
            ("sub", Value::Null),
            ("aud", Value::Null),
            ("exp", Value::Null),
        ] {
            let mut changed = claims(&issuer);
            changed[name] = value.clone();
            if value.is_null() {
                changed.as_object_mut().unwrap().remove(name);
            }
            let token = sign(&changed, "a", "at+jwt", 1);
            assert_eq!(status(&app, &token).await, 401, "{name} = {value}");
        }
        let good = claims(&issuer);
        assert_eq!(status(&app, &sign(&good, "a", "JWT", 1)).await, 401, "jeton d'identité");
        assert_eq!(status(&app, &sign(&good, "a", "at+jwt", 2)).await, 401, "signé par un autre");
        assert_eq!(status(&app, "n'importe quoi").await, 401);
        // Des noms de clé inventés ne font pas relire les clés à chaque fois.
        for kid in ["b", "c", "z"] {
            assert_eq!(status(&app, &sign(&good, kid, "at+jwt", 1)).await, 401, "clé {kid}");
        }
        assert_eq!(reads.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn an_unreachable_issuer_is_not_a_bad_token() {
        let issuer = "http://127.0.0.1:1/auth/v1/";
        let token = sign(&claims(issuer), "a", "at+jwt", 1);
        assert_eq!(status(&app(issuer), &token).await, 503);
    }

    #[tokio::test]
    async fn the_logged_in_account_still_works() {
        let app = app("http://127.0.0.1:1/");
        assert_eq!(call(&app, "/mcp", Some(("x-forwarded-user", "u2"))).await.2["id"], "u2");
    }

    #[test]
    fn settings_are_checked() {
        assert!(Tokens::new("/mcp", "https://a.fr/", &[CLAUDE]).is_err());
        assert!(Tokens::new("https://a.fr/mcp?x=1", "https://a.fr/", &[CLAUDE]).is_err());
        assert!(Tokens::new(RESOURCE, "https://a.fr/", &[]).is_err());
    }
}
