use super::{ApiError, internal};
use axum::{
    Json,
    extract::{Path, Query},
    http::{StatusCode, header},
    response::{Html, IntoResponse},
};
use serde::{Deserialize, Serialize};
use tokio::task;
use uuid::Uuid;

const PAGE_SIZE: i64 = 20;
const MAX_OFFSET: i64 = 1_000_000;
const FIELDS: &str =
    "id, release_date::text AS release_date, title, added, changed, fixed, is_published, revision";

#[derive(Default, Deserialize)]
pub(super) struct Page {
    offset: Option<i64>,
}

impl Page {
    fn offset(self) -> Result<i64, ApiError> {
        self.offset
            .filter(|value| *value < 0 || *value > MAX_OFFSET)
            .map_or(Ok(self.offset.unwrap_or_default()), |_| {
                Err((StatusCode::BAD_REQUEST, "Invalid patch notes page."))
            })
    }
}

#[derive(Serialize)]
pub(super) struct Note {
    id: Uuid,
    release_date: String,
    title: String,
    added: String,
    changed: String,
    fixed: String,
    is_published: bool,
    revision: i32,
}

impl From<postgres::Row> for Note {
    fn from(row: postgres::Row) -> Self {
        Self {
            id: row.get("id"),
            release_date: row.get("release_date"),
            title: row.get("title"),
            added: row.get("added"),
            changed: row.get("changed"),
            fixed: row.get("fixed"),
            is_published: row.get("is_published"),
            revision: row.get("revision"),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Input {
    release_date: String,
    title: String,
    added: String,
    changed: String,
    fixed: String,
    is_published: bool,
    revision: Option<i32>,
}

impl Input {
    fn validate(&mut self) -> Result<(), ApiError> {
        self.title = self.title.trim().to_owned();
        for section in [&mut self.added, &mut self.changed, &mut self.fixed] {
            *section = section.trim().to_owned();
        }
        let date = self.release_date.as_bytes();
        let valid_date = date.len() == 10
            && date.iter().enumerate().all(|(i, b)| {
                if i == 4 || i == 7 {
                    *b == b'-'
                } else {
                    b.is_ascii_digit()
                }
            });
        if !valid_date
            || self.title.is_empty()
            || self.title.chars().count() > 120
            || [&self.added, &self.changed, &self.fixed]
                .iter()
                .all(|section| section.is_empty())
            || [&self.added, &self.changed, &self.fixed]
                .iter()
                .any(|section| section.chars().count() > 6000)
            || [&self.title, &self.added, &self.changed, &self.fixed]
                .iter()
                .any(|text| text.contains('\0'))
        {
            return Err((
                StatusCode::BAD_REQUEST,
                "Enter a date, title, and at least one patch note section.",
            ));
        }
        Ok(())
    }
}

async fn list(published_only: bool, offset: i64) -> Result<Vec<Note>, ApiError> {
    task::spawn_blocking(move || {
        let query = format!(
            "SELECT {FIELDS} FROM vmotter.patch_notes WHERE (NOT $1 OR is_published)
                             ORDER BY release_date DESC, id DESC LIMIT $2 OFFSET $3"
        );
        Ok(crate::storage::connect()?
            .query(&query, &[&published_only, &(PAGE_SIZE + 1), &offset])?
            .into_iter()
            .map(Note::from)
            .collect())
    })
    .await
    .map_err(internal)?
    .map_err(|error: anyhow::Error| internal(error))
}

#[derive(Serialize)]
pub(super) struct NotesPage {
    notes: Vec<Note>,
    previous_offset: Option<i64>,
    next_offset: Option<i64>,
}

async fn notes_page(published_only: bool, offset: i64) -> Result<NotesPage, ApiError> {
    let mut notes = list(published_only, offset).await?;
    let next_offset = (notes.len() > PAGE_SIZE as usize && offset + PAGE_SIZE <= MAX_OFFSET)
        .then_some(offset + PAGE_SIZE);
    notes.truncate(PAGE_SIZE as usize);
    Ok(NotesPage {
        notes,
        previous_offset: (offset > 0).then_some((offset - PAGE_SIZE).max(0)),
        next_offset,
    })
}

pub(super) async fn admin_list(Query(page): Query<Page>) -> Result<Json<NotesPage>, ApiError> {
    Ok(Json(notes_page(false, page.offset()?).await?))
}

pub(super) async fn create(Json(input): Json<Input>) -> Result<(StatusCode, Json<Note>), ApiError> {
    Ok((StatusCode::CREATED, Json(save(None, input).await?)))
}

pub(super) async fn update(
    Path(id): Path<Uuid>,
    Json(input): Json<Input>,
) -> Result<Json<Note>, ApiError> {
    Ok(Json(save(Some(id), input).await?))
}

async fn save(id: Option<Uuid>, mut input: Input) -> Result<Note, ApiError> {
    input.validate()?;
    if id.is_some() && input.revision.is_none_or(|revision| revision < 1) {
        return Err((
            StatusCode::BAD_REQUEST,
            "A patch note revision is required.",
        ));
    }
    let saved = task::spawn_blocking(move || -> anyhow::Result<_> {
        let mut db = crate::storage::connect()?;
        let new_id = id.unwrap_or_else(Uuid::new_v4);
        let params: &[&(dyn postgres::types::ToSql + Sync)] = &[
            &new_id,
            &input.release_date,
            &input.title,
            &input.added,
            &input.changed,
            &input.fixed,
            &input.is_published,
        ];
        let row = if id.is_some() {
            let query = format!(
                "UPDATE vmotter.patch_notes SET release_date=$2::text::date, title=$3,
                added=$4, changed=$5, fixed=$6, is_published=$7, revision=revision+1
                WHERE id=$1 AND revision=$8 RETURNING {FIELDS}"
            );
            let mut update_params = params.to_vec();
            update_params.push(&input.revision);
            db.query_opt(&query, &update_params)?
        } else {
            let query = format!(
                "INSERT INTO vmotter.patch_notes
                (id, release_date, title, added, changed, fixed, is_published)
                VALUES ($1, $2::text::date, $3, $4, $5, $6, $7) RETURNING {FIELDS}"
            );
            db.query_opt(&query, params)?
        };
        Ok(row.map(Note::from))
    })
    .await
    .map_err(internal)?
    .map_err(|error| {
        use postgres::error::SqlState;
        match error
            .downcast_ref::<postgres::Error>()
            .and_then(postgres::Error::code)
        {
            Some(&SqlState::INVALID_DATETIME_FORMAT | &SqlState::DATETIME_FIELD_OVERFLOW) => {
                (StatusCode::BAD_REQUEST, "Enter a valid patch note date.")
            }
            _ => internal(error),
        }
    })?;
    saved.ok_or((
        StatusCode::CONFLICT,
        "This patch note changed. Refresh before saving.",
    ))
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

pub(super) async fn public_page(Query(page): Query<Page>) -> impl IntoResponse {
    let result = async {
        let page = notes_page(true, page.offset()?).await?;
        let mut content = String::new();
        if page.notes.is_empty() {
            content.push_str("<p>공개된 패치 노트가 없습니다.</p>");
        }
        for note in &page.notes {
            use std::fmt::Write;
            let _ = write!(
                content,
                "<article><time>{}</time><h2>{}</h2>",
                escape(&note.release_date),
                escape(&note.title)
            );
            for (label, body) in [
                ("추가", &note.added),
                ("변경", &note.changed),
                ("수정", &note.fixed),
            ] {
                if !body.is_empty() {
                    let _ = write!(
                        content,
                        "<h3>{label}</h3><p class=\"body\">{}</p>",
                        escape(body)
                    );
                }
            }
            content.push_str("</article>");
        }
        use std::fmt::Write;
        for (link, label) in [(page.previous_offset, "이전"), (page.next_offset, "다음")] {
            if let Some(offset) = link {
                let _ = write!(content, "<a href=\"?offset={offset}\">{label}</a> ");
            }
        }
        Ok::<_, ApiError>(Html(include_str!("patch_notes.html").replacen(
            "<!-- notes -->",
            &content,
            1,
        )))
    }
    .await;
    (
        [
            (header::CACHE_CONTROL, "no-store"),
            (
                header::CONTENT_SECURITY_POLICY,
                "default-src 'none'; style-src 'unsafe-inline'; img-src 'self'; base-uri 'none'; frame-ancestors 'none'",
            ),
        ],
        result,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_stored_content_in_public_html() {
        assert_eq!(
            escape("<img src=\"x\">&'"),
            "&lt;img src=&quot;x&quot;&gt;&amp;&#39;"
        );
    }
    #[tokio::test]
    #[ignore = "requires an empty PostgreSQL database via VMOTTER_DATABASE_URL"]
    async fn drafts_and_stale_edits_do_not_change_the_public_history() -> anyhow::Result<()> {
        tokio::task::spawn_blocking(crate::storage::initialize).await??;
        let input = |published, revision| Input {
            release_date: "2026-12-17".into(),
            title: "A new note".into(),
            added: "One change".into(),
            changed: String::new(),
            fixed: String::new(),
            is_published: published,
            revision,
        };
        let draft = save(None, input(false, None)).await.unwrap();
        assert!(
            list(false, 0)
                .await
                .unwrap()
                .iter()
                .any(|entry| entry.id == draft.id)
        );
        assert!(
            list(true, 0)
                .await
                .unwrap()
                .iter()
                .all(|entry| entry.id != draft.id)
        );
        let published = save(Some(draft.id), input(true, Some(draft.revision)))
            .await
            .unwrap();
        assert!(
            list(true, 0)
                .await
                .unwrap()
                .iter()
                .any(|entry| entry.id == draft.id)
        );
        let Err((status, _)) = save(Some(draft.id), input(false, Some(draft.revision))).await
        else {
            panic!("a stale revision was accepted");
        };
        assert_eq!(status, StatusCode::CONFLICT);
        save(Some(draft.id), input(false, Some(published.revision)))
            .await
            .unwrap();
        tokio::task::spawn_blocking(crate::storage::initialize).await??;
        let live = list(true, 0).await.unwrap();
        assert!(live.iter().all(|entry| entry.id != draft.id));
        Ok(())
    }
    #[tokio::test]
    #[ignore = "requires an empty PostgreSQL database via VMOTTER_DATABASE_URL"]
    async fn public_and_admin_pages_return_offsets_for_their_own_visible_rows() -> anyhow::Result<()>
    {
        tokio::task::spawn_blocking(|| -> anyhow::Result<()> {
            crate::storage::initialize()?;
            crate::storage::connect()?.execute(
                "INSERT INTO vmotter.patch_notes (id, release_date, title, added, is_published)
                 SELECT gen_random_uuid(), DATE '2026-12-17', 'Test note', 'New feature', false
                 FROM generate_series(1, $1::bigint)",
                &[&(PAGE_SIZE + 1)],
            )?;
            Ok(())
        })
        .await??;
        let public = notes_page(true, 0).await.unwrap();
        assert!(public.notes.iter().all(|note| note.is_published));
        assert_eq!(public.next_offset, None);
        let first = notes_page(false, 0).await.unwrap();
        assert_eq!(first.notes.len(), PAGE_SIZE as usize);
        assert_eq!(first.previous_offset, None);
        let offset = first.next_offset.expect("admin has another page");
        let second = notes_page(false, offset).await.unwrap();
        assert_eq!(second.previous_offset, Some(0));
        assert_eq!(second.next_offset, None);
        assert!(
            second
                .notes
                .iter()
                .all(|second| first.notes.iter().all(|first| first.id != second.id))
        );
        Ok(())
    }
}
