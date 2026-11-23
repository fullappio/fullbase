use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Write};

use flate2::{Compression, GzBuilder, write::GzEncoder};
use serde::Serialize;
use sha2::{Digest, Sha256};
use worker::{
    Date, Env, Result,
    d1::{D1Database, D1PreparedStatement, D1Type},
};

use super::{CLAIMED, archive::File, objects::Owner};

const FILENAME: &str = "code.tar.gz";
const PART_BYTES: usize = 5 * 1024 * 1024;
const CLEANUP_DELAY_MS: i64 = 15 * 60 * 1000;

#[derive(Serialize)]
struct Part {
    number: usize,
    object_key: String,
    sha256: String,
    size: usize,
}

pub(super) struct Archive {
    pub size: u64,
    sha256: String,
    parts: Vec<Part>,
}

pub(super) fn site(files: &BTreeMap<String, File>, directories: &BTreeSet<String>) -> io::Result<Vec<u8>> {
    let mut tar = builder();
    for path in directories {
        let mut directory = tar::Header::new_gnu();
        directory.set_entry_type(tar::EntryType::Directory);
        directory.set_size(0);
        directory.set_mode(0o755);
        tar.append_data(&mut directory, path, io::empty())?;
    }
    for (path, file) in files {
        append_file(&mut tar, path, &file.bytes, file.modified_at)?;
    }
    tar.into_inner()?.finish()
}

pub(super) fn worker(bytes: &[u8]) -> io::Result<Vec<u8>> {
    let mut tar = builder();
    append_file(&mut tar, "worker.json", bytes, 0)?;
    tar.into_inner()?.finish()
}

fn builder() -> tar::Builder<GzEncoder<Vec<u8>>> {
    tar::Builder::new(GzBuilder::new().mtime(0).write(Vec::new(), Compression::fast()))
}

fn append_file(out: &mut tar::Builder<impl Write>, path: &str, bytes: &[u8], modified_at: u64) -> io::Result<()> {
    let mut regular = tar::Header::new_gnu();
    regular.set_entry_type(tar::EntryType::Regular);
    regular.set_size(bytes.len() as u64);
    regular.set_mode(0o644);
    regular.set_mtime(modified_at);
    out.append_data(&mut regular, path, bytes)
}

impl Archive {
    pub async fn stage(db: &D1Database, env: &Env, owner: &Owner<'_>, bytes: Vec<u8>) -> Result<Self> {
        let sha256 = format!("{:x}", Sha256::digest(&bytes));
        let parts = bytes
            .chunks(PART_BYTES)
            .enumerate()
            .map(|(index, part)| Part {
                number: index + 1,
                object_key: format!(
                    "compute-output/{}/{}/{}/{}/{}",
                    owner.job.project_id,
                    owner.job.deployment_id,
                    owner.namespace(&sha256),
                    owner.lease,
                    index + 1
                ),
                sha256: format!("{:x}", Sha256::digest(part)),
                size: part.len(),
            })
            .collect::<Vec<_>>();
        let encoded = serde_json::to_string(&parts)?;
        let expires = Date::now().as_millis() as i64 + CLEANUP_DELAY_MS;
        let reserved = db
            .prepare(format!(
                "INSERT INTO platform_storage_gc(object_key,remove_after_ms)
             SELECT json_extract(value,'$.object_key'),?4 FROM json_each(?5)
             WHERE {CLAIMED} AND EXISTS (
                 SELECT 1 FROM platform_compute_deployments
                 WHERE (project_id,id,source_sequence)=(?1,?2,?6) AND status='building'
             )
             ON CONFLICT(object_key) DO UPDATE SET remove_after_ms=max(remove_after_ms,excluded.remove_after_ms)"
            ))
            .bind_refs([
                &D1Type::Text(&owner.job.project_id),
                &D1Type::Text(&owner.job.deployment_id),
                &D1Type::Text(owner.lease),
                &D1Type::Real(expires as f64),
                &D1Type::Text(&encoded),
                &D1Type::Text(&owner.deployment.source_sequence),
            ])?
            .run()
            .await?
            .meta()?
            .and_then(|meta| meta.changes);
        if reserved.is_none_or(|count| count as usize != parts.len()) {
            return Err("Build lease ended before the output archive was reserved.".into());
        }
        let bucket = env.bucket("FILES")?;
        for (part, body) in parts.iter().zip(bytes.chunks(PART_BYTES)) {
            bucket.put(&part.object_key, body.to_vec()).execute().await?;
        }
        Ok(Self { size: bytes.len() as u64, sha256, parts })
    }

    pub fn append_publication(
        &self,
        db: &D1Database,
        base: &[D1Type<'_>; 3],
        sequence: &D1Type<'_>,
        statements: &mut Vec<D1PreparedStatement>,
        guard: &str,
    ) -> Result<()> {
        let list = serde_json::to_string(&self.parts)?;
        let bindings = base.iter().chain([sequence]);
        statements.push(db.prepare(format!(
            "INSERT INTO platform_compute_archives(project_id,deployment_id,deployment_sequence,kind,filename,size,part_count,sha256)
             SELECT ?1,?2,?4,'output',?5,?6,?7,?8 WHERE {guard}
             ON CONFLICT(project_id,deployment_id,kind) DO NOTHING"
        )).bind_refs(bindings.clone().chain([
            &D1Type::Text(FILENAME),&D1Type::Real(self.size as f64),&D1Type::Integer(self.parts.len() as i32),
            &D1Type::Text(&self.sha256),
        ]))?);
        statements.push(
            db.prepare(format!(
            "INSERT INTO platform_compute_archive_parts(project_id,deployment_id,kind,number,object_key,sha256,size)
             SELECT ?1,?2,'output',json_extract(value,'$.number'),json_extract(value,'$.object_key'),
                   json_extract(value,'$.sha256'),json_extract(value,'$.size')
             FROM json_each(?5) WHERE {guard} AND changes()=1"
        ))
            .bind_refs(bindings.chain([&D1Type::Text(&list)]))?,
        );
        statements.push(db.prepare(
            "DELETE FROM platform_storage_gc
             WHERE object_key IN (SELECT json_extract(value,'$.object_key') FROM json_each(?1))
               AND EXISTS (SELECT 1 FROM platform_compute_archive_parts WHERE object_key=platform_storage_gc.object_key)"
        ).bind_refs([&D1Type::Text(&list)])?);
        Ok(())
    }
}
