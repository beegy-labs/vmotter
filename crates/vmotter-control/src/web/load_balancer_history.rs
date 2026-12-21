use super::*;
use serde_json::json;

struct Pending {
    project_id: String,
    id: Uuid,
    hostname: String,
    start: i64,
    counters: Value,
}

fn pending_batch() -> Result<Vec<Pending>> {
    let mut client = crate::storage::connect()?;
    client.execute(
        "DELETE FROM vmotter.load_balancer_samples_pending
         WHERE window_start < EXTRACT(EPOCH FROM now()) - 3600",
        &[],
    )?;
    Ok(client.query(
        "SELECT project_id, load_balancer_id, hostname, window_start, counters
         FROM vmotter.load_balancer_samples_pending WHERE uploaded_at IS NULL ORDER BY window_start, load_balancer_id, hostname LIMIT 512",
        &[],
    )?.into_iter().map(|row| Pending {
        project_id: row.get(0),
        id: row.get(1),
        hostname: row.get(2),
        start: row.get(3),
        counters: row.get(4),
    }).collect())
}

fn acknowledge(batch: Vec<Pending>) -> Result<()> {
    let mut client = crate::storage::connect()?;
    let entries = batch
        .iter()
        .map(|sample| {
            json!({
                "id": sample.id,
                "hostname": sample.hostname,
                "window_start": sample.start,
            })
        })
        .collect::<Vec<_>>();
    client.execute(
        "UPDATE vmotter.load_balancer_samples_pending AS pending SET uploaded_at = now()
         FROM jsonb_to_recordset($1) AS entry(id uuid, hostname text, window_start bigint)
         WHERE (pending.load_balancer_id, pending.hostname, pending.window_start) =
               (entry.id, entry.hostname, entry.window_start)",
        &[&json!(entries)],
    )?;
    Ok(())
}

async fn transfer(settings: &instance_history::Settings) -> Result<()> {
    let batch = task::spawn_blocking(pending_batch).await??;
    if batch.is_empty() {
        return Ok(());
    }
    let mut body = b"INSERT INTO vmotter.load_balancer_samples FORMAT JSONEachRow\n".to_vec();
    for sample in &batch {
        serde_json::to_writer(
            &mut body,
            &json!({
                "project_id": sample.project_id,
                "load_balancer_id": sample.id,
                "hostname": sample.hostname,
                "window_start": sample.start,
                "requests": sample.counters["requests"],
                "received_bytes": sample.counters["received_bytes"],
                "sent_bytes": sample.counters["sent_bytes"],
                "errors_5xx": sample.counters["errors_5xx"],
            }),
        )?;
        body.push(b'\n');
    }
    settings.query(&body).await?;
    task::spawn_blocking(move || acknowledge(batch)).await?
}

pub(super) async fn flush(app: App) {
    let Some(settings) = &app.config.instance_history else {
        return;
    };
    let mut interval = tokio::time::interval(Duration::from_secs(30));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        interval.tick().await;
        if let Err(error) = transfer(settings).await {
            eprintln!("VMOtter load balancer history: {error:#}");
        }
    }
}


pub(super) async fn history(
    State(app): State<App>,
    Path(id): Path<Uuid>,
    axum::Extension(auth::ProjectScope(project)): axum::Extension<auth::ProjectScope>,
    Query(query): Query<instance_history::HistoryQuery>,
) -> Result<Json<Vec<Value>>, ApiError> {
    let unavailable = (
        StatusCode::NOT_FOUND,
        "Load balancer history is not available.",
    );
    let settings = app
        .config
        .instance_history
        .as_ref()
        .filter(|config| config.load_balancers)
        .ok_or(unavailable)?;
    let hours = query.hours()?;
    if !crate::identity::project_accounts::valid_slug(&project) {
        return Err(unavailable);
    }
    let owner = project.clone();
    let owned = task::spawn_blocking(move || -> Result<bool> {
        Ok(crate::storage::connect()?.query_opt(
            "SELECT 1 FROM vmotter.load_balancer_identities b
             LEFT JOIN vmotter.observation_balancer_policy p ON p.balancer_id=b.id
             WHERE b.id=$1 AND b.project_id=$2 AND coalesce(p.mode,'legacy') IN ('legacy','shadow')",
            &[&id, &owner],
        )?.is_some())
    })
    .await
    .map_err(internal)?
    .map_err(internal)?;
    if !owned {
        return Err(unavailable);
    }
    let query = format!(
        "SELECT hostname, window_start, requests, received_bytes, sent_bytes, errors_5xx
         FROM vmotter.load_balancer_samples FINAL
         WHERE project_id = '{project}' AND load_balancer_id = toUUID('{id}')
         AND window_start >= toUnixTimestamp(now() - INTERVAL {hours} HOUR)
         ORDER BY window_start DESC, hostname LIMIT 3000
         SETTINGS output_format_json_quote_64bit_integers = 0 FORMAT JSONEachRow"
    );
    let bytes = settings.query(query.as_bytes()).await.map_err(|_| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            "Load balancer history is temporarily unavailable.",
        )
    })?;
    Ok(Json(
        serde_json::Deserializer::from_slice(&bytes)
            .into_iter::<Value>()
            .collect::<serde_json::Result<_>>()
            .map_err(internal)?,
    ))
}
