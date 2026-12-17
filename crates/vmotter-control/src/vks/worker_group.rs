use crate::{
    jobs::{self, LaunchOptions},
    worker_releases::{Catalog, Release},
    worker_rollout,
};
use anyhow::Result;
use postgres::Client;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use uuid::Uuid;
use vmotter_worker::VmSize;

pub(crate) fn node_name(request: Uuid) -> String {
    // OpenYurt matches this name against the conversion Job's generated pod name.
    // Kubernetes keeps only 58 bytes of the prefix before adding a pod suffix.
    format!("w-{}", request.simple())
}

pub(crate) fn group_id(project: &str, name: &str) -> String {
    if project == jobs::DEFAULT_PROJECT {
        return name.to_owned();
    }
    let identity = Sha256::digest(format!("{project}/{name}"));
    let id = Uuid::from_bytes(identity[..16].try_into().expect("SHA-256 prefix"));
    format!("p-{}", id.simple())
}

#[derive(Serialize)]
pub(crate) struct Group {
    pub(crate) release_id: String,
    desired_count: i32,
    template_id: Option<Uuid>,
    template_revision: Option<i32>,
    vcpus: Option<i32>,
    memory_mib: Option<i32>,
    root_disk_gib: i32,
    data_disk_gib: i32,
    pub(crate) subnet_id: Option<Uuid>,
}

#[derive(Serialize)]
pub(crate) struct Status {
    pub(crate) group: Option<Group>,
    nodes: Vec<jobs::Job>,
}

pub(crate) fn status(project: &str, name: &str) -> Result<Status> {
    let mut db = crate::storage::connect()?;
    let mut tx = db
        .build_transaction()
        .isolation_level(postgres::IsolationLevel::RepeatableRead)
        .read_only(true)
        .start()?;
    let id = group_id(project, name);
    let group = tx
        .query_opt(
            "SELECT release_id, desired_count, template_id, template_revision, vcpus, memory_mib, root_disk_gib, data_disk_gib, subnet_id FROM vmotter.worker_group WHERE id = $1 AND project_id=$2",
            &[&id,&project],
        )?
        .map(|row| Group {
            release_id: row.get(0),
            desired_count: row.get(1),
            template_id: row.get(2),
            template_revision: row.get(3),
            vcpus: row.get(4),
            memory_mib: row.get(5),
            root_disk_gib: row.get(6),
            data_disk_gib: row.get(7),
            subnet_id: row.get(8),
        });
    let nodes = tx
        .query(
            "SELECT * FROM vmotter.jobs WHERE worker_group_id = $1 AND project_id=$2
         AND deletion_state IS DISTINCT FROM 'deleted' ORDER BY created_at, id",
            &[&id,&project],
        )?
        .into_iter()
        .map(jobs::Job::from)
        .collect();
    tx.commit()?;
    Ok(Status { group, nodes })
}

pub(crate) fn list(project: &str) -> Result<Vec<serde_json::Value>> {
    Ok(crate::storage::connect()?.query(
        "SELECT jsonb_build_object('name', coalesce(g.display_name,g.id), 'id', g.resource_id, 'project_id', g.project_id, 'release_id', g.release_id, 'desired', g.desired_count,
          'ready', count(j.id) FILTER (WHERE j.worker_node_ready AND j.deletion_state IS NULL),
          'vcpus', g.vcpus, 'memory_mib', g.memory_mib, 'subnet_id', g.subnet_id)
         FROM vmotter.worker_group g LEFT JOIN vmotter.jobs j ON j.worker_group_id=g.id AND j.project_id=g.project_id
         WHERE g.project_id=$1 GROUP BY g.id ORDER BY coalesce(g.display_name,g.id)", &[&project])?.into_iter().map(|row| row.get(0)).collect())
}

pub(crate) fn set_desired(
    project: &str,
    name: &str,
    create: bool,
    release_id: &str,
    image: &str,
    template_id: Uuid,
    template_revision: i32,
    desired_count: i32,
    placement: Option<(Uuid, String)>,
    reserved_networks: &[String],
) -> Result<bool> {
    let id = group_id(project, name);
    let display_name = (project != jobs::DEFAULT_PROJECT).then_some(name);
    if display_name.is_some() && placement.is_none() { return Ok(false); }
    let mut db = crate::storage::connect()?;
    let mut tx = db.transaction()?;
    tx.query_one("SELECT pg_advisory_xact_lock(197011, 5)", &[])?;
    let subnet = placement.as_ref().map(|(subnet, _)| *subnet);
    let subnet_worker = placement.as_ref().map(|(_, worker)| worker.as_str());
    if let Some(subnet) = subnet {
        let eligible: bool = tx.query_one(
            "SELECT EXISTS (
                SELECT 1 FROM vmotter.subnets s JOIN vmotter.vpcs v ON v.id=s.vpc_id
                JOIN vmotter.fleet_sites site ON site.zone_id=s.zone_id
                JOIN vmotter.fleet_hosts h ON h.site_id=site.id
                WHERE s.id=$1 AND s.vni IS NOT NULL AND v.project_id=$4 AND NOT s.external_dhcp
                  AND h.worker_name=$2
                  AND NOT EXISTS (SELECT 1 FROM unnest($3::text[]) AS r(prefix) WHERE r.prefix::cidr && s.prefix)
             ) AND ($4<>$5 OR NOT EXISTS (
                SELECT 1 FROM vmotter.worker_group g
                JOIN vmotter.subnets assigned ON assigned.id=g.subnet_id
                JOIN vmotter.subnets requested ON requested.id=$1
                WHERE g.project_id=$4 AND assigned.vpc_id<>requested.vpc_id
             ))",
            &[&subnet, &subnet_worker, &reserved_networks, &project, &jobs::DEFAULT_PROJECT],
        )?.get(0);
        if !eligible {
            return Ok(false);
        }
    }
    let existing = tx.query_opt(
        "SELECT id FROM vmotter.worker_group WHERE id = $1 FOR UPDATE",
        &[&id],
    )?;
    if create && existing.is_some() {
        return Ok(false);
    }
    if worker_rollout::active(&mut tx)?.is_some() {
        return Ok(false);
    }
    let changed = tx.execute(
        "UPDATE vmotter.worker_group SET desired_count = $4
         WHERE id = $5 AND release_id = $1 AND template_id = $2 AND template_revision = $3
           AND desired_count <= $4 AND subnet_id IS NOT DISTINCT FROM $6
           AND subnet_worker IS NOT DISTINCT FROM $7 AND project_id=$8",
        &[
            &release_id,
            &template_id,
            &template_revision,
            &desired_count,
            &id,
            &subnet,
            &subnet_worker,
            &project,
        ],
    )?;
    if changed == 1 {
        tx.commit()?;
        return Ok(true);
    }
    let initialized = tx.execute(
        "INSERT INTO vmotter.worker_group (id, release_id, desired_count, template_id,
                                          template_revision, vcpus, memory_mib, root_disk_gib, data_disk_gib, subnet_id, subnet_worker, project_id, display_name)
         SELECT $6, $1, $4, $2, $3, vcpus, memory_mib, root_disk_gib, data_disk_gib, $7, $8, $9, $10 FROM vmotter.instance_templates
         WHERE id = $2 AND revision = $3 AND enabled AND image = $5
         ON CONFLICT (id) DO UPDATE SET
           desired_count = EXCLUDED.desired_count,
           template_id = EXCLUDED.template_id,
           template_revision = EXCLUDED.template_revision,
           vcpus = EXCLUDED.vcpus,
           memory_mib = EXCLUDED.memory_mib,
           root_disk_gib = EXCLUDED.root_disk_gib,
           data_disk_gib = EXCLUDED.data_disk_gib
         WHERE worker_group.release_id = EXCLUDED.release_id AND worker_group.project_id=EXCLUDED.project_id
           AND worker_group.desired_count <= EXCLUDED.desired_count
           AND worker_group.template_id IS NULL
           AND worker_group.subnet_id IS NOT DISTINCT FROM EXCLUDED.subnet_id
           AND worker_group.subnet_worker IS NOT DISTINCT FROM EXCLUDED.subnet_worker",
        &[
            &release_id,
            &template_id,
            &template_revision,
            &desired_count,
            &image,
            &id,
            &subnet,
            &subnet_worker,
            &project,
            &display_name,
        ],
    )?;
    tx.commit()?;
    Ok(initialized == 1)
}

/// Queue one member while holding the group row lock. The job itself is the durable reservation.
pub(crate) fn reconcile(
    releases: &Catalog, supported: impl Fn(&Release) -> bool,
    approved_vpcs: &std::collections::BTreeSet<Uuid>,
) -> Result<()> {
    let mut db = crate::storage::connect()?;
    let mut tx = db.transaction()?;
    if worker_rollout::active(&mut tx)?.is_some() {
        return Ok(());
    }
    let groups = tx.query(
        "SELECT g.release_id,g.desired_count,g.template_id,g.template_revision,g.vcpus,g.memory_mib,
                g.root_disk_gib,g.data_disk_gib,g.id,g.subnet_id,g.subnet_worker,g.project_id,s.vpc_id
         FROM vmotter.worker_group g LEFT JOIN vmotter.subnets s ON s.id=g.subnet_id ORDER BY g.id FOR UPDATE OF g",
        &[],
    )?;
    for group in groups {
        let name: String = group.get(8);
        let release_id: String = group.get(0);
        let project: String = group.get(11);
        if project != jobs::DEFAULT_PROJECT && !group.get::<_,Option<Uuid>>(12).is_some_and(|vpc| approved_vpcs.contains(&vpc)) {
            continue;
        }
        let Some(release) = releases.get(&release_id) else {
            continue;
        };
        if !supported(release) {
            continue;
        }
        let row = tx.query_one(
            "SELECT count(*), coalesce(bool_or(status <> 'succeeded' OR NOT worker_node_ready), false)
             FROM vmotter.jobs WHERE worker_group_id = $1 AND project_id = $2 AND deletion_state IS DISTINCT FROM 'deleted'",
            &[&name, &project],
        )?;
        if row.get::<_, i64>(0) >= i64::from(group.get::<_, i32>(1)) || row.get::<_, bool>(1) {
            continue;
        }
        let (Some(template_id), Some(vcpus), Some(memory_mib)) = (
            group.get::<_, Option<Uuid>>(2),
            group.get::<_, Option<i32>>(4),
            group.get::<_, Option<i32>>(5),
        ) else {
            continue;
        };
        let request = Uuid::new_v4();
        let subnet_host: Option<String> = group.get(10);
        let queued = jobs::queue_sized_in(
            &mut tx,
            request,
            subnet_host.as_deref(),
            &node_name(request),
            &release.image,
            VmSize {
                vcpus: vcpus.try_into()?,
                memory_mib: memory_mib.try_into()?,
                root_disk_gib: group.get::<_, i32>(6).try_into()?,
                data_disk_gib: group.get::<_, i32>(7).try_into()?,
            },
            LaunchOptions {
                project_id: Some(project),
                worker_release_id: Some(release_id),
                worker_group_id: Some(name),
                template_id: Some(template_id),
                subnet_id: group.get(9),
                ..LaunchOptions::default()
            },
        );
        match queued {
            Err(error) if error.is::<crate::compute::quota::Exceeded>() => continue,
            outcome => { outcome?; }
        }
        break;
    }
    tx.commit()?;
    Ok(())
}

pub(crate) fn placement_counts(db: &mut Client, job: Uuid) -> Result<BTreeMap<String, i64>> {
    Ok(db
        .query(
            "SELECT host, count(*) FROM vmotter.jobs
             WHERE worker_release_id IS NOT NULL AND status IN ('queued', 'running', 'succeeded')
               AND deletion_state IS NULL AND host <> $2
               AND id IS DISTINCT FROM (
                   SELECT old_job FROM vmotter.worker_replacements WHERE new_job = $1
               )
             GROUP BY host",
            &[&job, &jobs::UNASSIGNED_WORKER],
        )?
        .into_iter()
        .map(|row| (row.get(0), row.get(1)))
        .collect())
}

pub(crate) fn provisioned() -> Result<Vec<jobs::Job>> {
    Ok(crate::storage::connect()?
        .query(
            "SELECT * FROM vmotter.jobs WHERE worker_release_id IS NOT NULL
         AND status = 'succeeded' AND deletion_state IS NULL ORDER BY created_at, id",
            &[],
        )?
        .into_iter()
        .map(jobs::Job::from)
        .collect())
}

pub(crate) fn record_membership(
    db: &mut postgres::Client,
    job: Uuid,
    uid: Option<&str>,
    ready: bool,
    error: Option<&str>,
) -> Result<()> {
    let mut tx = db.transaction()?;
    tx.execute(
        "UPDATE vmotter.jobs SET worker_node_uid = coalesce(worker_node_uid, $2),
         worker_node_ready = $3, worker_node_error = $4 WHERE id = $1",
        &[&job, &uid, &ready, &error],
    )?;
    if let Some(node_id) = uid.and_then(|uid| Uuid::parse_str(uid).ok()) {
        tx.execute(
            "UPDATE vmotter.network_port_bindings b SET cluster_id='default',node_uid=$3
             FROM vmotter.jobs j WHERE j.id=$1 AND j.network_port_id=b.port_id
             AND j.result->>'id'=b.vm_id::text AND j.worker_node_uid=$2
             AND (b.node_uid IS NULL OR (b.node_uid::text=$2 AND b.cluster_id='default'))",
            &[&job,&uid,&node_id],
        )?;
    }
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires an empty PostgreSQL database via VMOTTER_DATABASE_URL"]
    fn managed_groups_accept_multiple_subnets_in_one_vpc() -> Result<()> {
        crate::storage::initialize()?;
        let mut db = crate::storage::connect()?;
        let subnets = db.query(
            "WITH region AS (INSERT INTO vmotter.network_regions(name) VALUES ('lab') RETURNING id),
             zone AS (INSERT INTO vmotter.network_zones(region_id,name) SELECT id,'zone' FROM region RETURNING id,region_id),
             site AS (INSERT INTO vmotter.fleet_sites(zone_id,name) SELECT id,'rack' FROM zone RETURNING id),
             worker AS (INSERT INTO vmotter.fleet_hosts(worker_name,site_id) SELECT 'worker',id FROM site),
             vpcs AS (INSERT INTO vmotter.vpcs(project_id,region_id,name)
                      SELECT 'default',r.id,v.name FROM region r CROSS JOIN (VALUES ('alpha'),('beta')) v(name)
                      RETURNING id,region_id,name)
             INSERT INTO vmotter.subnets(vpc_id,zone_id,region_id,name,prefix,vni)
             SELECT v.id,z.id,z.region_id,s.name,s.prefix::cidr,s.vni
             FROM zone z JOIN vpcs v USING(region_id) JOIN (VALUES
               ('alpha','one','172.30.1.0/24',4101), ('alpha','two','172.30.2.0/24',4102),
               ('beta','three','172.30.3.0/24',4103)
             ) s(vpc,name,prefix,vni) ON s.vpc=v.name RETURNING id,name", &[],
        )?.into_iter().map(|row| (row.get::<_,String>(1),row.get::<_,Uuid>(0))).collect::<BTreeMap<_,_>>();
        db.execute("INSERT INTO vmotter.worker_releases(id,spec) VALUES ('test','{}')", &[])?;
        let (template, revision) = db.query_one(
            "INSERT INTO vmotter.instance_templates(id,name,image,vcpus,memory_mib) VALUES (gen_random_uuid(),'worker','test',2,2048)
             RETURNING id,revision", &[],
        ).map(|row| (row.get::<_,Uuid>(0),row.get::<_,i32>(1)))?;
        let create = |name: &str| set_desired(jobs::DEFAULT_PROJECT,name,true,"test","test",template,revision,1,
            Some((subnets[name],"worker".into())),&[]);
        assert!(create("one")?);
        assert!(create("two")?);
        assert!(!create("three")?);

        db.execute("UPDATE vmotter.worker_group SET desired_count=0", &[])?;
        db.execute("INSERT INTO vmotter.projects (id,owner) VALUES ('alice','alice'), ('bob','bob')", &[])?;
        let tenant_subnets = db.query(
            "WITH vpcs AS (INSERT INTO vmotter.vpcs(project_id,region_id,name)
              SELECT p,r.id,p FROM vmotter.network_regions r CROSS JOIN (VALUES ('alice'),('bob')) x(p)
              WHERE r.name='lab' RETURNING id,region_id,project_id)
             INSERT INTO vmotter.subnets(vpc_id,zone_id,region_id,name,prefix,vni)
             SELECT v.id,z.id,z.region_id,v.project_id,
               CASE WHEN v.project_id='alice' THEN '172.30.4.0/24'::cidr ELSE '172.30.5.0/24'::cidr END,
               CASE WHEN v.project_id='alice' THEN 4104 ELSE 4105 END
             FROM vpcs v JOIN vmotter.network_zones z USING (region_id) RETURNING id,name,vpc_id", &[],
        )?.into_iter().map(|row| (row.get::<_,String>(1),(row.get::<_,Uuid>(0),row.get::<_,Uuid>(2)))).collect::<BTreeMap<_,_>>();
        let scoped = |project, subnet| set_desired(project,"web",true,"test","test",template,revision,1,
            Some((subnet,"worker".into())),&[]);
        assert!(!scoped("alice",tenant_subnets["bob"].0)?);
        assert!(scoped("alice",tenant_subnets["alice"].0)?);
        assert!(scoped("bob",tenant_subnets["bob"].0)?);
        assert_eq!(list("alice")?.len(),1);
        assert_eq!(list("bob")?[0]["name"],"web");
        assert!(status(jobs::DEFAULT_PROJECT,"web")?.group.is_none());
        let catalog = serde_json::from_value(serde_json::json!({"test":{"image":"test",
            "image_sha256":"0".repeat(64),"kubernetes":"1.38.0","openyurt":"1","containerd":"2","cni":"1"}}))?;
        reconcile(&catalog, |_| true, &std::collections::BTreeSet::new())?;
        assert!(status("alice","web")?.nodes.is_empty());
        let approved = tenant_subnets.values().map(|(_,vpc)| *vpc).collect();
        reconcile(&catalog, |_| true, &approved)?;
        reconcile(&catalog, |_| true, &approved)?;
        for project in ["alice","bob"] {
            let state = status(project,"web")?;
            let worker = &state.nodes[0];
            assert_eq!(state.nodes.len(),1);
            assert_eq!(worker.project_id,project);
            assert_eq!(worker.worker_vm_name(),worker.name);
            let subnet: Uuid = db.query_one("SELECT subnet_id FROM vmotter.network_ports WHERE id=$1", &[&worker.network_port_id])?.get(0);
            assert_eq!(subnet,tenant_subnets[project].0);
        }
        let update = Uuid::new_v4();
        db.execute("INSERT INTO vmotter.worker_rollouts(id,target_release,releases,group_id) VALUES ($1,'test',ARRAY['test'],$2)",
            &[&update,&group_id("alice","web")])?;
        assert!(worker_rollout::latest("bob","web")?.is_none());
        assert!(!worker_rollout::resume(update,"bob")?);
        assert!(worker_rollout::resume(update,"alice")?);
        Ok(())
    }
    #[test]
    fn openyurt_conversion_pod_keeps_the_full_node_name() {
        let request = Uuid::new_v4();
        let name = node_name(request);
        let pod_prefix = format!("node-servant-conversion-{name}");
        assert!(pod_prefix.len() <= 58);
        assert_eq!(
            Uuid::parse_str(name.trim_start_matches("w-")).unwrap(),
            request
        );
    }
}
