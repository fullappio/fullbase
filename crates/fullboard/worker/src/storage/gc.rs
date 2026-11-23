use serde::Deserialize;
use worker::{
    Bucket, Date, Env, Result,
    d1::{D1Database, D1Type},
};

#[derive(Deserialize)]
struct Garbage {
    object_key: String,
}

#[derive(Deserialize)]
struct UploadGarbage {
    object_key: String,
    upload_id: String,
}

pub async fn collect(env: &Env) -> Result<()> {
    let db = env.d1("PLATFORM")?;
    let now = Date::now().as_millis().to_string();
    db.prepare(
        "DELETE FROM platform_storage_files WHERE rowid IN (
            SELECT rowid FROM platform_storage_files
            WHERE state = 'uploading' AND reserved_until_ms < CAST(?1 AS INTEGER)
            ORDER BY reserved_until_ms LIMIT 100
         )",
    )
    .bind_refs([&D1Type::Text(&now)])?
    .run()
    .await?;
    let bucket = env.bucket("FILES")?;
    abort_deleted_uploads(&db, &bucket).await?;
    let keys = db
        .prepare(
            "SELECT object_key FROM platform_storage_gc WHERE remove_after_ms <= CAST(?1 AS INTEGER)
         AND NOT EXISTS (SELECT 1 FROM platform_storage_files WHERE object_key = platform_storage_gc.object_key)
         AND NOT EXISTS (SELECT 1 FROM platform_compute_upload_parts WHERE object_key = platform_storage_gc.object_key)
         AND NOT EXISTS (SELECT 1 FROM platform_compute_archive_parts WHERE object_key = platform_storage_gc.object_key)
         ORDER BY remove_after_ms, object_key LIMIT 100",
        )
        .bind_refs([&D1Type::Text(&now)])?
        .all()
        .await?
        .results::<Garbage>()?
        .into_iter()
        .map(|garbage| garbage.object_key)
        .collect::<Vec<_>>();
    if keys.is_empty() {
        return Ok(());
    }
    bucket.delete_multiple(keys.iter().map(String::as_str).collect()).await?;
    let keys = serde_json::to_string(&keys)?;
    db.prepare("DELETE FROM platform_storage_gc WHERE object_key IN (SELECT value FROM json_each(?1))")
        .bind_refs([&D1Type::Text(&keys)])?
        .run()
        .await?;
    Ok(())
}

async fn abort_deleted_uploads(db: &D1Database, bucket: &Bucket) -> Result<()> {
    let uploads = db
        .prepare("SELECT object_key, upload_id FROM platform_storage_upload_gc ORDER BY object_key, upload_id LIMIT 25")
        .all()
        .await?
        .results::<UploadGarbage>()?;
    for upload in uploads {
        let handle = bucket.resume_multipart_upload(&upload.object_key, &upload.upload_id)?;
        if let Err(error) = handle.abort().await {
            let detail = error.to_string();
            if !detail.contains("NoSuchUpload")
                && !detail.contains("multipart upload does not exist")
                && bucket.head(&upload.object_key).await?.is_none()
            {
                worker::console_error!("Failed to abort a removed multipart upload: {error}");
                continue;
            }
        }
        db.prepare("DELETE FROM platform_storage_upload_gc WHERE object_key = ?1 AND upload_id = ?2")
            .bind_refs([upload.object_key.as_str(), &upload.upload_id].map(D1Type::Text).iter())?
            .run()
            .await?;
    }
    Ok(())
}
