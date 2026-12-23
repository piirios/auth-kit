//! Base Postgres partagée : une base et un compte par app.

use std::time::Duration;

use anyhow::{Context, Result};
use sqlx::postgres::{PgConnection, PgPoolOptions};
use sqlx::{Connection, PgPool};

/// Ouvre la base indiquée par `DATABASE_URL`, avec quatre connexions au plus.
///
/// Pendant un déploiement, deux versions tournent ensemble : à quatre chacune, plus une pour
/// [`exclusive`], elles tiennent dans les dix connexions que le serveur accorde.
pub async fn connect() -> Result<PgPool> {
    let url = crate::secret("DATABASE_URL")?.context("DATABASE_URL manque")?;
    PgPoolOptions::new()
        .max_connections(4)
        .acquire_timeout(Duration::from_secs(10))
        .connect(&url)
        .await
        .context("connexion à la base")
}

/// Exécute `task` si aucune autre version de l'app n'exécute déjà une tâche du même nom.
/// Sinon, rend `None` tout de suite.
///
/// Le verrou vit sur une connexion à part. Il est rendu avec elle, même si la tâche est abandonnée
/// ou si le programme est tué. À prendre pour un passage de quelques minutes, pas pour toujours.
pub async fn exclusive<T>(pool: &PgPool, name: &str, task: impl Future<Output = T>) -> Result<Option<T>> {
    let mut lock =
        PgConnection::connect_with(&pool.connect_options()).await.context("connexion du verrou")?;
    let free: bool = sqlx::query_scalar("select pg_try_advisory_lock(hashtextextended($1, 0))")
        .bind(name)
        .fetch_one(&mut lock)
        .await
        .context("prise du verrou")?;
    let result = if free { Some(task.await) } else { None };
    let _ = lock.close().await;
    Ok(result)
}
