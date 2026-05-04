use std::env;

use aegis_orchestrator::auth::hash_password;
use chrono::Utc;
use sqlx::{PgPool, postgres::PgPoolOptions};
use uuid::Uuid;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let mut args = env::args().skip(1);
    let email = args
        .next()
        .ok_or_else(|| anyhow::anyhow!("missing email"))?;
    let role = args.next().ok_or_else(|| anyhow::anyhow!("missing role"))?;
    let password = args
        .next()
        .ok_or_else(|| anyhow::anyhow!("missing password"))?;

    if !matches!(role.as_str(), "admin" | "customer") {
        anyhow::bail!("role must be admin or customer");
    }
    if password.len() < 10 {
        anyhow::bail!("password must be at least 10 characters");
    }

    let database_url = env::var("DATABASE_URL")
        .unwrap_or_else(|_| "postgres://aegis:aegis@127.0.0.1:5433/aegis".to_string());
    let db: PgPool = PgPoolOptions::new()
        .max_connections(2)
        .connect(&database_url)
        .await?;
    sqlx::migrate!("./migrations").run(&db).await?;

    let password_hash = hash_password(&password)?;
    sqlx::query(
        r#"
        INSERT INTO users (id, email, role, password_hash, created_at)
        VALUES ($1, $2, $3, $4, $5)
        ON CONFLICT (email) DO UPDATE
        SET role = EXCLUDED.role,
            password_hash = EXCLUDED.password_hash
        "#,
    )
    .bind(Uuid::new_v4())
    .bind(&email)
    .bind(&role)
    .bind(password_hash)
    .bind(Utc::now())
    .execute(&db)
    .await?;

    println!("upserted {role} user {email}");
    Ok(())
}
