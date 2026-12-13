//! Only the blob tables are isolated: users, machines and sessions stay in
//! `public`.

use futures_util::FutureExt;

const BLOB_TABLES: &str = "\
    CREATE TABLE daemon_blobs (LIKE public.daemon_blobs INCLUDING ALL); \
    CREATE TABLE blob_uploaders (LIKE public.blob_uploaders INCLUDING ALL); \
    ALTER TABLE blob_uploaders \
        ADD FOREIGN KEY (hash) REFERENCES daemon_blobs(hash) ON DELETE CASCADE, \
        ADD FOREIGN KEY (user_id) REFERENCES public.users(id) ON DELETE CASCADE; \
    CREATE TABLE session_blob_links (LIKE public.session_blob_links INCLUDING ALL); \
    ALTER TABLE session_blob_links \
        ADD FOREIGN KEY (session_id) REFERENCES public.sessions(id) ON DELETE CASCADE; \
    CREATE TABLE session_attachments (LIKE public.session_attachments INCLUDING ALL); \
    CREATE TABLE plugins (LIKE public.plugins INCLUDING ALL);";

pub async fn with_isolated_blobs<F, Fut>(name: &str, test: F)
where
    F: FnOnce(sqlx::PgPool) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let Some(url) = cctui_server_kernel::test_support::db_url(name) else { return };
    let schema = format!("blob_test_{}", uuid::Uuid::new_v4().simple());
    let admin = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect(&url)
        .await
        .expect("connect test db");
    let path = format!("SET search_path = {schema}, public");
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!("CREATE SCHEMA {schema}; {path}; {BLOB_TABLES}")))
        .execute(&admin)
        .await
        .unwrap();
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(4)
        .after_connect(move |conn, _| {
            let path = path.clone();
            Box::pin(async move {
                sqlx::raw_sql(sqlx::AssertSqlSafe(path)).execute(conn).await?;
                Ok(())
            })
        })
        .connect(&url)
        .await
        .expect("connect test db");
    let result = std::panic::AssertUnwindSafe(test(pool.clone())).catch_unwind().await;
    pool.close().await;
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!("DROP SCHEMA {schema} CASCADE")))
        .execute(&admin)
        .await
        .unwrap();
    admin.close().await;
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
}
