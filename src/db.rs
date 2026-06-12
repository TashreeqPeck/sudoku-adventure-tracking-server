use std::collections::HashMap;
use std::path::Path;

use anyhow::Context;
use chrono::Utc;
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::{Row, SqlitePool};

#[derive(Debug, Clone)]
pub struct UserRecord {
    pub id: i64,
    pub display_name: String,
    pub email: Option<String>,
}

pub async fn init_pool(data_dir: &Path) -> anyhow::Result<SqlitePool> {
    std::fs::create_dir_all(data_dir).context("create data dir")?;
    let db_path = data_dir.join("progress.sqlite");
    let opts = SqliteConnectOptions::new()
        .filename(&db_path)
        .create_if_missing(true);
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(opts)
        .await
        .context("connect sqlite")?;

    sqlx::query(
        r#"CREATE TABLE IF NOT EXISTS progress (
        puzzle_number INTEGER PRIMARY KEY,
        solved INTEGER NOT NULL DEFAULT 0,
        skipped INTEGER NOT NULL DEFAULT 0,
        video_used TEXT,
        time_seconds INTEGER,
        updated_at TEXT NOT NULL
    )"#,
    )
    .execute(&pool)
    .await?;

    sqlx::query(
        r#"CREATE TABLE IF NOT EXISTS app_settings (
        key TEXT PRIMARY KEY,
        value TEXT NOT NULL,
        updated_at TEXT NOT NULL
    )"#,
    )
    .execute(&pool)
    .await?;

    migrate_columns(&pool).await?;
    migrate_users_and_progress(&pool).await?;
    Ok(pool)
}

async fn migrate_columns(pool: &SqlitePool) -> anyhow::Result<()> {
    let cols: Vec<String> = sqlx::query("PRAGMA table_info(progress)")
        .fetch_all(pool)
        .await?
        .into_iter()
        .filter_map(|r| r.try_get::<String, _>("name").ok())
        .collect();
    if !cols.iter().any(|c| c == "skipped") {
        sqlx::query("ALTER TABLE progress ADD COLUMN skipped INTEGER NOT NULL DEFAULT 0")
            .execute(pool)
            .await?;
    }
    if !cols.iter().any(|c| c == "video_used") {
        sqlx::query("ALTER TABLE progress ADD COLUMN video_used TEXT")
            .execute(pool)
            .await?;
    }
    Ok(())
}

async fn progress_has_user_id(pool: &SqlitePool) -> anyhow::Result<bool> {
    let cols: Vec<String> = sqlx::query("PRAGMA table_info(progress)")
        .fetch_all(pool)
        .await?
        .into_iter()
        .filter_map(|r| r.try_get::<String, _>("name").ok())
        .collect();
    Ok(cols.iter().any(|c| c == "user_id"))
}

async fn migrate_users_and_progress(pool: &SqlitePool) -> anyhow::Result<()> {
    sqlx::query(
        r#"CREATE TABLE IF NOT EXISTS users (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        oidc_sub TEXT NOT NULL UNIQUE,
        email TEXT,
        display_name TEXT,
        created_at TEXT NOT NULL,
        last_login_at TEXT NOT NULL
    )"#,
    )
    .execute(pool)
    .await?;

    sqlx::query(
        r#"CREATE TABLE IF NOT EXISTS user_settings (
        user_id INTEGER NOT NULL,
        key TEXT NOT NULL,
        value TEXT NOT NULL,
        updated_at TEXT NOT NULL,
        PRIMARY KEY (user_id, key)
    )"#,
    )
    .execute(pool)
    .await?;

    if !progress_has_user_id(pool).await? {
        let mut tx = pool.begin().await?;
        sqlx::query(
            r#"CREATE TABLE progress_new (
            user_id INTEGER,
            puzzle_number INTEGER NOT NULL,
            solved INTEGER NOT NULL DEFAULT 0,
            skipped INTEGER NOT NULL DEFAULT 0,
            video_used TEXT,
            time_seconds INTEGER,
            updated_at TEXT NOT NULL,
            PRIMARY KEY (user_id, puzzle_number)
        )"#,
        )
        .execute(&mut *tx)
        .await?;

        sqlx::query(
            r#"INSERT INTO progress_new (user_id, puzzle_number, solved, skipped, video_used, time_seconds, updated_at)
            SELECT NULL, puzzle_number, solved, skipped, video_used, time_seconds, updated_at FROM progress"#,
        )
        .execute(&mut *tx)
        .await?;

        sqlx::query("DROP TABLE progress")
            .execute(&mut *tx)
            .await?;
        sqlx::query("ALTER TABLE progress_new RENAME TO progress")
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        tracing::info!("migrated progress table to per-user schema");
    }

    Ok(())
}

async fn find_user_id_by_oidc_sub(pool: &SqlitePool, oidc_sub: &str) -> anyhow::Result<Option<i64>> {
    sqlx::query_scalar("SELECT id FROM users WHERE oidc_sub = ?")
        .bind(oidc_sub)
        .fetch_optional(pool)
        .await
        .map_err(Into::into)
}

async fn find_user_id_by_email(pool: &SqlitePool, email: &str) -> anyhow::Result<Option<i64>> {
    sqlx::query_scalar(
        r#"SELECT id FROM users
        WHERE email IS NOT NULL AND LOWER(email) = LOWER(?)
        ORDER BY (SELECT COUNT(*) FROM progress p WHERE p.user_id = users.id) DESC, id ASC
        LIMIT 1"#,
    )
    .bind(email)
    .fetch_optional(pool)
    .await
    .map_err(Into::into)
}

async fn update_user_login(
    pool: &SqlitePool,
    user_id: i64,
    oidc_sub: Option<&str>,
    email: Option<&str>,
    display_name: &str,
    now: &str,
) -> anyhow::Result<()> {
    if let Some(sub) = oidc_sub {
        sqlx::query(
            r#"UPDATE users SET oidc_sub = ?, email = ?, display_name = ?, last_login_at = ? WHERE id = ?"#,
        )
        .bind(sub)
        .bind(email)
        .bind(display_name)
        .bind(now)
        .bind(user_id)
        .execute(pool)
        .await?;
    } else {
        sqlx::query(
            r#"UPDATE users SET email = ?, display_name = ?, last_login_at = ? WHERE id = ?"#,
        )
        .bind(email)
        .bind(display_name)
        .bind(now)
        .bind(user_id)
        .execute(pool)
        .await?;
    }
    Ok(())
}

async fn merge_duplicate_user_into(
    pool: &SqlitePool,
    keep_id: i64,
    duplicate_id: i64,
) -> anyhow::Result<()> {
    if keep_id == duplicate_id {
        return Ok(());
    }

    let mut tx = pool.begin().await?;

    sqlx::query(
        r#"INSERT INTO progress (user_id, puzzle_number, solved, skipped, video_used, time_seconds, updated_at)
        SELECT ?, puzzle_number, solved, skipped, video_used, time_seconds, updated_at
        FROM progress WHERE user_id = ?
        ON CONFLICT(user_id, puzzle_number) DO NOTHING"#,
    )
    .bind(keep_id)
    .bind(duplicate_id)
    .execute(&mut *tx)
    .await?;

    sqlx::query(
        r#"INSERT INTO user_settings (user_id, key, value, updated_at)
        SELECT ?, key, value, updated_at FROM user_settings WHERE user_id = ?
        ON CONFLICT(user_id, key) DO NOTHING"#,
    )
    .bind(keep_id)
    .bind(duplicate_id)
    .execute(&mut *tx)
    .await?;

    sqlx::query("DELETE FROM progress WHERE user_id = ?")
        .bind(duplicate_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM user_settings WHERE user_id = ?")
        .bind(duplicate_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM users WHERE id = ?")
        .bind(duplicate_id)
        .execute(&mut *tx)
        .await?;

    tx.commit().await?;
    tracing::info!(keep_id, duplicate_id, "merged duplicate OIDC user into email-matched account");
    Ok(())
}

pub async fn upsert_user_from_oidc(
    pool: &SqlitePool,
    oidc_sub: &str,
    email: Option<&str>,
    display_name: Option<&str>,
) -> anyhow::Result<UserRecord> {
    let now = Utc::now().to_rfc3339();
    let name = display_name
        .filter(|s| !s.is_empty())
        .or(email)
        .unwrap_or(oidc_sub);

    let by_sub = find_user_id_by_oidc_sub(pool, oidc_sub).await?;
    let by_email = match email.filter(|s| !s.is_empty()) {
        Some(e) => find_user_id_by_email(pool, e).await?,
        None => None,
    };

    let id = match (by_sub, by_email) {
        (Some(sub_id), Some(email_id)) if sub_id != email_id => {
            merge_duplicate_user_into(pool, email_id, sub_id).await?;
            update_user_login(pool, email_id, Some(oidc_sub), email, name, &now).await?;
            tracing::info!(
                user_id = email_id,
                oidc_sub,
                email,
                "re-linked OIDC subject to existing user matched by email"
            );
            email_id
        }
        (Some(user_id), _) => {
            update_user_login(pool, user_id, None, email, name, &now).await?;
            user_id
        }
        (None, Some(user_id)) => {
            update_user_login(pool, user_id, Some(oidc_sub), email, name, &now).await?;
            tracing::info!(
                user_id,
                oidc_sub,
                email,
                "re-linked OIDC subject to existing user matched by email"
            );
            user_id
        }
        (None, None) => {
            sqlx::query_scalar(
                r#"INSERT INTO users (oidc_sub, email, display_name, created_at, last_login_at)
                VALUES (?, ?, ?, ?, ?)
                RETURNING id"#,
            )
            .bind(oidc_sub)
            .bind(email)
            .bind(name)
            .bind(&now)
            .bind(&now)
            .fetch_one(pool)
            .await?
        }
    };

    Ok(UserRecord {
        id,
        display_name: name.to_string(),
        email: email.map(|s| s.to_string()),
    })
}

pub async fn claim_legacy_data(pool: &SqlitePool, user_id: i64) -> anyhow::Result<()> {
    let other_owned: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM progress WHERE user_id IS NOT NULL AND user_id != ?",
    )
    .bind(user_id)
    .fetch_one(pool)
    .await?;
    if other_owned > 0 {
        return Ok(());
    }

    let unclaimed: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM progress WHERE user_id IS NULL")
        .fetch_one(pool)
        .await?;
    if unclaimed == 0 {
        return Ok(());
    }

    let mut tx = pool.begin().await?;
    sqlx::query("UPDATE progress SET user_id = ? WHERE user_id IS NULL")
        .bind(user_id)
        .execute(&mut *tx)
        .await?;

    let (include, exclude) = load_legacy_filter_settings(&mut *tx).await?;
    if !include.is_empty() || !exclude.is_empty() {
        let now = Utc::now().to_rfc3339();
        for (key, value) in [("filters_include", include), ("filters_exclude", exclude)] {
            if value.is_empty() {
                continue;
            }
            sqlx::query(
                r#"INSERT INTO user_settings (user_id, key, value, updated_at)
                VALUES (?, ?, ?, ?)
                ON CONFLICT(user_id, key) DO UPDATE SET
                  value = excluded.value,
                  updated_at = excluded.updated_at"#,
            )
            .bind(user_id)
            .bind(key)
            .bind(&value)
            .bind(&now)
            .execute(&mut *tx)
            .await?;
        }
    }
    tx.commit().await?;
    tracing::info!(user_id, rows = unclaimed, "claimed legacy progress for first user");
    Ok(())
}

async fn load_legacy_filter_settings(
    conn: &mut sqlx::sqlite::SqliteConnection,
) -> anyhow::Result<(String, String)> {
    let rows = sqlx::query("SELECT key, value FROM app_settings WHERE key IN (?, ?)")
        .bind("filters_include")
        .bind("filters_exclude")
        .fetch_all(&mut *conn)
        .await?;
    let mut include = String::new();
    let mut exclude = String::new();
    for row in rows {
        let key: String = row.try_get("key")?;
        let value: String = row.try_get("value")?;
        match key.as_str() {
            "filters_include" => include = value,
            "filters_exclude" => exclude = value,
            _ => {}
        }
    }
    Ok((include, exclude))
}

pub async fn list_users(pool: &SqlitePool) -> anyhow::Result<Vec<UserRecord>> {
    let rows = sqlx::query("SELECT id, display_name, email FROM users ORDER BY display_name")
        .fetch_all(pool)
        .await?;
    Ok(rows
        .into_iter()
        .filter_map(|r| {
            Some(UserRecord {
                id: r.try_get("id").ok()?,
                display_name: r.try_get("display_name").ok()?,
                email: r.try_get("email").ok(),
            })
        })
        .collect())
}

pub async fn get_user(pool: &SqlitePool, user_id: i64) -> anyhow::Result<Option<UserRecord>> {
    let r = sqlx::query("SELECT id, display_name, email FROM users WHERE id = ?")
        .bind(user_id)
        .fetch_optional(pool)
        .await?;
    Ok(r.map(|row| UserRecord {
        id: row.get("id"),
        display_name: row.get("display_name"),
        email: row.try_get("email").ok(),
    }))
}

pub async fn load_progress_map(
    pool: &SqlitePool,
    user_id: i64,
) -> anyhow::Result<HashMap<i32, crate::logic::ProgressRow>> {
    let rows = sqlx::query(
        "SELECT puzzle_number, solved, skipped, video_used, time_seconds FROM progress WHERE user_id = ?",
    )
    .bind(user_id)
    .fetch_all(pool)
    .await?;
    let mut m = HashMap::new();
    for r in rows {
        let num: i32 = r.try_get("puzzle_number")?;
        m.insert(
            num,
            crate::logic::ProgressRow {
                solved: r.get::<i64, _>("solved") != 0,
                skipped: r.get::<i64, _>("skipped") != 0,
                video_used: r.try_get("video_used").ok(),
                time_seconds: r.try_get("time_seconds").ok(),
            },
        );
    }
    Ok(m)
}

pub async fn upsert_progress(
    pool: &SqlitePool,
    user_id: i64,
    puzzle_number: i32,
    solved: bool,
    skipped: bool,
    video_used: Option<&str>,
    time_seconds: Option<i64>,
) -> anyhow::Result<()> {
    let now = Utc::now().to_rfc3339();
    sqlx::query(
        r#"INSERT INTO progress (user_id, puzzle_number, solved, skipped, video_used, time_seconds, updated_at)
        VALUES (?, ?, ?, ?, ?, ?, ?)
        ON CONFLICT(user_id, puzzle_number) DO UPDATE SET
          solved = excluded.solved,
          skipped = excluded.skipped,
          video_used = excluded.video_used,
          time_seconds = excluded.time_seconds,
          updated_at = excluded.updated_at"#,
    )
    .bind(user_id)
    .bind(puzzle_number)
    .bind(if solved { 1i64 } else { 0 })
    .bind(if skipped { 1i64 } else { 0 })
    .bind(video_used)
    .bind(time_seconds)
    .bind(now)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn get_progress_row(
    pool: &SqlitePool,
    user_id: i64,
    puzzle_number: i32,
) -> anyhow::Result<Option<crate::logic::ProgressRow>> {
    let r = sqlx::query(
        "SELECT solved, skipped, video_used, time_seconds FROM progress WHERE user_id = ? AND puzzle_number = ?",
    )
    .bind(user_id)
    .bind(puzzle_number)
    .fetch_optional(pool)
    .await?;
    Ok(r.map(|row| crate::logic::ProgressRow {
        solved: row.get::<i64, _>("solved") != 0,
        skipped: row.get::<i64, _>("skipped") != 0,
        video_used: row.try_get("video_used").ok(),
        time_seconds: row.try_get("time_seconds").ok(),
    }))
}

pub async fn import_progress_from_csv_records(
    pool: &SqlitePool,
    user_id: i64,
    records: &[HashMap<String, String>],
    replace_all: bool,
) -> anyhow::Result<usize> {
    use crate::logic::{get_time_string_from_import_row, parse_solved_from_import, parse_time_to_seconds};

    let mut tx = pool.begin().await?;
    if replace_all {
        sqlx::query("DELETE FROM progress WHERE user_id = ?")
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
    }
    let mut n = 0usize;
    let now = Utc::now().to_rfc3339();
    for row in records {
        let num_str = row.get("Puzzle Number").map(|s| s.as_str()).unwrap_or("").trim();
        let Ok(num) = num_str.parse::<i32>() else {
            continue;
        };
        let solved = parse_solved_from_import(row);
        let tstr = get_time_string_from_import_row(row);
        let time_seconds = if tstr.is_empty() {
            None
        } else {
            parse_time_to_seconds(&tstr)
        };
        sqlx::query(
            r#"INSERT INTO progress (user_id, puzzle_number, solved, skipped, video_used, time_seconds, updated_at)
            VALUES (?, ?, ?, 0, NULL, ?, ?)
            ON CONFLICT(user_id, puzzle_number) DO UPDATE SET
              solved = excluded.solved,
              skipped = 0,
              video_used = NULL,
              time_seconds = excluded.time_seconds,
              updated_at = excluded.updated_at"#,
        )
        .bind(user_id)
        .bind(num)
        .bind(if solved { 1i64 } else { 0 })
        .bind(time_seconds)
        .bind(&now)
        .execute(&mut *tx)
        .await?;
        n += 1;
    }
    tx.commit().await?;
    Ok(n)
}

pub async fn load_filter_settings(pool: &SqlitePool, user_id: i64) -> anyhow::Result<(String, String)> {
    let rows = sqlx::query("SELECT key, value FROM user_settings WHERE user_id = ? AND key IN (?, ?)")
        .bind(user_id)
        .bind("filters_include")
        .bind("filters_exclude")
        .fetch_all(pool)
        .await?;

    let mut include = String::new();
    let mut exclude = String::new();
    for row in rows {
        let key: String = row.try_get("key")?;
        let value: String = row.try_get("value")?;
        match key.as_str() {
            "filters_include" => include = value,
            "filters_exclude" => exclude = value,
            _ => {}
        }
    }
    if include.is_empty() && exclude.is_empty() {
        return load_filter_settings_legacy(pool).await;
    }
    Ok((include, exclude))
}

async fn load_filter_settings_legacy(pool: &SqlitePool) -> anyhow::Result<(String, String)> {
    let rows = sqlx::query("SELECT key, value FROM app_settings WHERE key IN (?, ?)")
        .bind("filters_include")
        .bind("filters_exclude")
        .fetch_all(pool)
        .await?;

    let mut include = String::new();
    let mut exclude = String::new();
    for row in rows {
        let key: String = row.try_get("key")?;
        let value: String = row.try_get("value")?;
        match key.as_str() {
            "filters_include" => include = value,
            "filters_exclude" => exclude = value,
            _ => {}
        }
    }
    Ok((include, exclude))
}

pub async fn save_filter_settings(
    pool: &SqlitePool,
    user_id: i64,
    include: &str,
    exclude: &str,
) -> anyhow::Result<()> {
    let now = Utc::now().to_rfc3339();
    let mut tx = pool.begin().await?;
    for (key, value) in [("filters_include", include), ("filters_exclude", exclude)] {
        sqlx::query(
            r#"INSERT INTO user_settings (user_id, key, value, updated_at)
            VALUES (?, ?, ?, ?)
            ON CONFLICT(user_id, key) DO UPDATE SET
              value = excluded.value,
              updated_at = excluded.updated_at"#,
        )
        .bind(user_id)
        .bind(key)
        .bind(value)
        .bind(&now)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(())
}
