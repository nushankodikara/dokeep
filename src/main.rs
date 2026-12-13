//! Dokeep application entrypoint and CLI subcommands.

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{anyhow, Result};
use tokio::net::TcpListener;
use tokio::sync::Notify;
use tracing::info;
use tracing_subscriber::EnvFilter;

use dokeep::config::Config;
use dokeep::db::Database;
use dokeep::ops;
use dokeep::routes::{build_router, AppState};
use dokeep::worker;

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("dokeep=info")),
        )
        .init();

    let config = Config::from_env();
    config.ensure_dirs()?;

    let db = Database::open(&config.database_path, &config)?;

    // CLI subcommand: `dokeep export <output.zip>`
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("export") {
        let out_path = args
            .get(2)
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("dokeep-backup.zip"));
        let user_id = db
            .first_user_id()?
            .ok_or_else(|| anyhow!("No registered users found to export"))?;
        ops::export_backup_to_file(&db, &config, user_id, &out_path)?;
        println!("Backup exported to {}", out_path.display());
        return Ok(());
    }

    // CLI subcommand: `dokeep backup-s3`
    if args.get(1).map(String::as_str) == Some("backup-s3") {
        let user_id = db
            .first_user_id()?
            .ok_or_else(|| anyhow!("No registered users found to back up"))?;
        let s3_cfg = dokeep::s3::S3BackupConfig::from_env()?;
        let zip_bytes = ops::build_backup_zip_bytes(&db, &config, user_id)?;
        let ts = chrono::Utc::now().format("%Y%m%dT%H%M%SZ");
        let filename = format!("dokeep-backup-{ts}.zip");
        let target = dokeep::s3::upload_backup_to_s3(&s3_cfg, &filename, zip_bytes).await?;
        println!("Backup uploaded to {target}");
        return Ok(());
    }

    let queue_notify = Arc::new(Notify::new());

    worker::spawn_background_services(db.clone(), config.clone(), queue_notify.clone());

    let state = AppState {
        db,
        config: config.clone(),
        queue_notify,
    };
    let app = build_router(state);

    let listener = TcpListener::bind(&config.bind_addr).await?;
    info!("Dokeep server listening on http://{}", config.bind_addr);
    axum::serve(listener, app).await?;

    Ok(())
}
