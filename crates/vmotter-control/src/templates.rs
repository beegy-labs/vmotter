use crate::jobs;
use anyhow::Result;
use postgres::Row;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use vmotter_worker::VmSize;

#[derive(Serialize)]
pub(crate) struct Template {
    pub(crate) id: Uuid,
    name: String,
    pub(crate) image: String,
    #[serde(flatten)]
    pub(crate) size: VmSize,
    pub(crate) revision: i32,
    pub(crate) enabled: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TemplateInput {
    pub(crate) name: String,
    pub(crate) image: String,
    pub(crate) vcpus: u32,
    pub(crate) memory_mib: u32,
    #[serde(default = "default_root_disk_gib")]
    pub(crate) root_disk_gib: u32,
    #[serde(default = "default_data_disk_gib")]
    pub(crate) data_disk_gib: u32,
    pub(crate) enabled: bool,
}

fn default_root_disk_gib() -> u32 {
    VmSize::default().root_disk_gib
}

fn default_data_disk_gib() -> u32 {
    VmSize::default().data_disk_gib
}

impl From<Row> for Template {
    fn from(row: Row) -> Self {
        Self {
            id: row.get("id"),
            name: row.get("name"),
            image: row.get("image"),
            size: VmSize {
                vcpus: row.get::<_, i32>("vcpus") as u32,
                memory_mib: row.get::<_, i32>("memory_mib") as u32,
                root_disk_gib: row.get::<_, i32>("root_disk_gib") as u32,
                data_disk_gib: row.get::<_, i32>("data_disk_gib") as u32,
            },
            enabled: row.get("enabled"),
            revision: row.get("revision"),
        }
    }
}

pub(crate) fn list(include_disabled: bool) -> Result<Vec<Template>> {
    Ok(jobs::connect()?
        .query(
            "SELECT * FROM vmotter.instance_templates WHERE enabled OR $1
             ORDER BY vcpus, memory_mib, name, id",
            &[&include_disabled],
        )?
        .into_iter()
        .map(Template::from)
        .collect())
}

pub(crate) fn get(id: Uuid) -> Result<Option<Template>> {
    Ok(jobs::connect()?
        .query_opt(
            "SELECT * FROM vmotter.instance_templates WHERE id = $1",
            &[&id],
        )?
        .map(Template::from))
}

pub(crate) fn save(id: Option<Uuid>, input: TemplateInput) -> Result<Option<Template>> {
    let (id, query) = match id {
        Some(id) => (
            id,
            "UPDATE vmotter.instance_templates
             SET name = $2, image = $3, vcpus = $4, memory_mib = $5, enabled = $6,
                 root_disk_gib = $7, data_disk_gib = $8, revision = revision + 1
             WHERE id = $1 RETURNING *",
        ),
        None => (
            Uuid::new_v4(),
            "INSERT INTO vmotter.instance_templates (id, name, image, vcpus, memory_mib, enabled, root_disk_gib, data_disk_gib)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8) RETURNING *",
        ),
    };
    Ok(jobs::connect()?
        .query_opt(
            query,
            &[
                &id,
                &input.name,
                &input.image,
                &(input.vcpus as i32),
                &(input.memory_mib as i32),
                &input.enabled,
                &(input.root_disk_gib as i32),
                &(input.data_disk_gib as i32),
            ],
        )?
        .map(Template::from))
}

pub(crate) fn seed(image: &str) -> Result<()> {
    let mut client = jobs::connect()?;
    let mut transaction = client.transaction()?;
    transaction.query_one("SELECT pg_advisory_xact_lock(197011, 1)", &[])?;
    if !transaction
        .query_one(
            "SELECT EXISTS (SELECT FROM vmotter.instance_templates)",
            &[],
        )?
        .get::<_, bool>(0)
    {
        for (name, vcpus, memory) in [
            ("Small", 2_i32, 4096_i32),
            ("Medium", 4, 8192),
            ("Large", 8, 16384),
        ] {
            transaction.execute(
                "INSERT INTO vmotter.instance_templates (id, name, image, vcpus, memory_mib)
                 VALUES ($1, $2, $3, $4, $5)",
                &[&Uuid::new_v4(), &name, &image, &vcpus, &memory],
            )?;
        }
    }
    transaction.commit()?;
    Ok(())
}

pub(crate) fn seed_worker(image: &str) -> Result<()> {
    jobs::connect()?.execute(
        "INSERT INTO vmotter.instance_templates (id, name, image, vcpus, memory_mib)
         VALUES ('df1c800d-f44e-46bf-a239-30f5d8975db7', 'Kubernetes worker', $1, 6, 12288)
         ON CONFLICT DO NOTHING",
        &[&image],
    )?;
    Ok(())
}
