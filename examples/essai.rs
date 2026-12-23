//! Petite app complète. `essai.sh` la lance avec une vraie base pour vérifier la bibliothèque.

use std::time::Duration;

use anyhow::Result;
use auth_kit::{Denied, Server, User, db};
use axum::extract::{Path, State};
use axum::middleware::from_extractor;
use axum::routing::{get, post};
use axum::{Json, Router};
use sqlx::PgPool;

#[tokio::main]
async fn main() -> Result<()> {
    let pool = db::connect().await?;
    let private = Router::new()
        .route("/api/me", get(async |user: User| Json(user)))
        .route("/api/tasks/{id}", get(async |Path(id): Path<u32>| id.to_string()))
        .route("/api/admin", get(admin))
        .route("/api/sync", post(sync))
        .route("/api/slow", get(slow))
        // Toutes les routes ci-dessus exigent un compte, même sans paramètre `User`.
        .route_layer(from_extractor::<User>());
    let app = private
        .route("/", get(async |user: Option<User>| user.map_or("inconnu".into(), |user| user.email)))
        .fallback(async || "page")
        .with_state(pool.clone());
    let port: u16 = std::env::var("PORT")?.parse()?;
    Server::new(app).address(([0, 0, 0, 0], port)).database(&pool).run().await
}

async fn admin(user: User) -> Result<&'static str, Denied> {
    user.require_group("admin")?;
    Ok("admin")
}

async fn sync(State(pool): State<PgPool>) -> String {
    let work = tokio::time::sleep(Duration::from_secs(1));
    match db::exclusive(&pool, "sync", work).await {
        Ok(Some(())) => "fait".into(),
        Ok(None) => "déjà en cours".into(),
        Err(error) => format!("{error:#}"),
    }
}

async fn slow() -> &'static str {
    tokio::time::sleep(Duration::from_secs(2)).await;
    "fini"
}
