//! Only the blob tables are isolated; users, machines and sessions stay in
//! `public`. No foreign key may point into a shared table: dropping its
//! triggers there would wait on other tests' deletes, which cascade back into
//! this schema, a deadlock. Each statement runs alone, so setup holds at most
//! one lock on a shared table at a time.

use futures_util::FutureExt;

const BLOB_TABLES: [&str; 8] = [
    "daemon_blobs",
    "blob_uploaders",
    "session_blob_links",
    "session_attachments",
    "plugins",
    "blob_store_claims",
    "file_uploads",
    "file_upload_parts",
];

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
    let mut setup = vec![format!("CREATE SCHEMA {schema}")];
    setup.extend(
        BLOB_TABLES.map(|table| {
            format!("CREATE TABLE {schema}.{table} (LIKE public.{table} INCLUDING ALL)")
        }),
    );
    setup.push(format!(
        "ALTER TABLE {schema}.blob_uploaders ADD FOREIGN KEY (hash) \
         REFERENCES {schema}.daemon_blobs(hash) ON DELETE CASCADE"
    ));
    setup.push(format!(
        "ALTER TABLE {schema}.file_upload_parts ADD FOREIGN KEY (upload_id) \
         REFERENCES {schema}.file_uploads(id) ON DELETE CASCADE"
    ));
    for sql in setup {
        sqlx::query(sqlx::AssertSqlSafe(sql)).execute(&admin).await.unwrap();
    }
    let path = format!("SET search_path = {schema}, public");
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
    sqlx::query(sqlx::AssertSqlSafe(format!("DROP SCHEMA {schema} CASCADE")))
        .execute(&admin)
        .await
        .unwrap();
    admin.close().await;
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
}
