//! Utilisateur connecté, tel que le serveur le transmet en mode `proxy`.

use std::sync::OnceLock;

use anyhow::{Result, ensure};
use axum::Json;
use axum::extract::{FromRequestParts, OptionalFromRequestParts};
use axum::http::request::Parts;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use percent_encoding::percent_decode_str;
use serde::Serialize;

use crate::secret::on_server;

/// Compte connecté. En paramètre d'une route, il la ferme aux visiteurs sans compte.
///
/// `Option<User>` laisse passer tout le monde, pour une route publique qui salue ses habitués.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct User {
    /// Ne change jamais, contrairement à l'adresse mail : c'est lui qu'il faut garder en base.
    pub id: String,
    pub email: String,
    pub groups: Vec<String>,
}

/// Refus, rendu en JSON : `{ "error": "unauthorized" }` ou `{ "error": "forbidden" }`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Denied {
    /// Personne n'est connecté (401).
    NoUser,
    /// Le compte n'est pas dans le groupe demandé (403).
    WrongGroup,
}

impl User {
    pub fn in_group(&self, group: &str) -> bool {
        self.groups.iter().any(|name| name == group)
    }

    /// À écrire `user.require_group("admin")?` au début d'une route.
    pub fn require_group(&self, group: &str) -> Result<(), Denied> {
        if self.in_group(group) { Ok(()) } else { Err(Denied::WrongGroup) }
    }

    /// Traefik efface ces en-têtes quand un visiteur les envoie : ils viennent toujours de Rauthy.
    fn from_headers(headers: &HeaderMap) -> Option<Self> {
        let read = |name: &str| {
            let value = headers.get(name)?.to_str().ok()?;
            Some(percent_decode_str(value).decode_utf8().ok()?.into_owned())
        };
        let id = read("x-forwarded-user").filter(|id| !id.is_empty())?;
        let email = read("x-forwarded-user-email").unwrap_or_default();
        let groups = split(&read("x-forwarded-user-groups").unwrap_or_default());
        Some(Self { id, email, groups })
    }
}

fn split(groups: &str) -> Vec<String> {
    groups.split(',').map(str::trim).filter(|name| !name.is_empty()).map(str::to_owned).collect()
}

/// Faux utilisateur local : `DEV_USER` est son adresse mail, `DEV_GROUPS` ses groupes.
/// Refusé dans un conteneur du serveur, même si l'image contient la variable.
pub(crate) fn dev_user() -> Option<&'static User> {
    static USER: OnceLock<Option<User>> = OnceLock::new();
    USER.get_or_init(|| {
        let email = std::env::var("DEV_USER").ok()?;
        let groups = std::env::var("DEV_GROUPS").unwrap_or_default();
        make_dev_user(email, &groups, on_server()).ok()?
    })
    .as_ref()
}

/// Arrête le démarrage plutôt que d'ouvrir l'app à tous.
pub(crate) fn check_dev_user() -> Result<()> {
    make_dev_user(std::env::var("DEV_USER").unwrap_or_default(), "", on_server()).map(drop)
}

fn make_dev_user(email: String, groups: &str, on_server: bool) -> Result<Option<User>> {
    if email.is_empty() {
        return Ok(None);
    }
    ensure!(
        !on_server,
        "DEV_USER est réservé au développement local : le retirer de l'image et de deploy.toml"
    );
    Ok(Some(User { id: "dev".into(), email, groups: split(groups) }))
}

impl<S: Send + Sync> FromRequestParts<S> for User {
    type Rejection = Denied;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Denied> {
        // Posé par `Tokens`, donc par l'app elle-même : aucun visiteur ne peut l'écrire.
        if let Some(user) = parts.extensions.get::<Self>() {
            return Ok(user.clone());
        }
        Self::from_headers(&parts.headers).or_else(|| dev_user().cloned()).ok_or(Denied::NoUser)
    }
}

impl<S: Send + Sync> OptionalFromRequestParts<S> for User {
    type Rejection = Denied;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Option<Self>, Denied> {
        Ok(<Self as FromRequestParts<S>>::from_request_parts(parts, state).await.ok())
    }
}

impl IntoResponse for Denied {
    fn into_response(self) -> Response {
        let (status, error) = match self {
            Self::NoUser => (StatusCode::UNAUTHORIZED, "unauthorized"),
            Self::WrongGroup => (StatusCode::FORBIDDEN, "forbidden"),
        };
        (status, Json(serde_json::json!({ "error": error }))).into_response()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(list: &[(&'static str, &str)]) -> HeaderMap {
        list.iter().map(|(name, value)| (name.parse().unwrap(), value.parse().unwrap())).collect()
    }

    #[test]
    fn headers_are_decoded() {
        let user = User::from_headers(&headers(&[
            ("x-forwarded-user", "abc123"),
            ("x-forwarded-user-email", "chlo%C3%A9%25@exemple.fr"),
            ("x-forwarded-user-groups", "famille, admin,"),
        ]))
        .unwrap();
        assert_eq!((user.id.as_str(), user.email.as_str()), ("abc123", "chloé%@exemple.fr"));
        assert_eq!(user.groups, ["famille", "admin"]);
        assert_eq!(user.require_group("admin"), Ok(()));
        assert_eq!(user.require_group("adm"), Err(Denied::WrongGroup));
    }

    #[test]
    fn no_identifier_means_no_user() {
        assert_eq!(User::from_headers(&headers(&[("x-forwarded-user-email", "a@b.fr")])), None);
        assert_eq!(User::from_headers(&headers(&[("x-forwarded-user", "")])), None);
        assert_eq!(User::from_headers(&headers(&[("x-forwarded-user", "%FF")])), None);
    }

    #[test]
    fn the_local_user_never_reaches_the_server() {
        let make = |on_server| make_dev_user("a@b.fr".into(), "x,y", on_server);
        assert_eq!(make(false).unwrap().unwrap().groups, ["x", "y"]);
        assert!(make(true).is_err());
        assert_eq!(make_dev_user(String::new(), "", true).unwrap(), None);
    }
}
