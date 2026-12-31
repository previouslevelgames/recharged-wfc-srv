//! The HD texture pack the launcher offers to download on its Extras page
//! (docs/profiles.md, "Texture pack"). Owners set it on the admin dashboard's
//! Settings page: where its author keeps it, and what the file must be. The
//! server only tells launchers the address; it never keeps nor sends the pack.
//! Every change is a row of its own; only the newest one is offered, until it
//! is removed.

use reqwest::Url;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use time::OffsetDateTime;

/// The longest name, author and file name, in characters.
pub const MAX_TEXT: usize = 80;
/// The longest link, in characters.
pub const MAX_LINK: usize = 1000;
/// The largest pack: what a zip archive of the plain kind holds.
pub const MAX_BYTES: i64 = 4 << 30;

/// A pack as an owner gives it.
#[derive(Clone, Debug, Deserialize)]
pub struct Form {
    pub name: String,
    pub author: String,
    /// The author's own page; empty for none.
    #[serde(default)]
    pub author_page: String,
    pub link: String,
    pub file_name: String,
    pub bytes: i64,
    pub sha256: String,
}

/// The pack as the launcher gets it.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Pack {
    pub id: i64,
    pub name: String,
    pub author: String,
    /// Where the author's name leads: their channel or website.
    pub author_page: Option<String>,
    pub file_name: String,
    /// The file itself.
    pub url: String,
    /// What a browser opens when the launcher can't get the file.
    pub page: String,
    pub bytes: i64,
    pub sha256: String,
}

/// The pack with who set it, for the Settings page. The launcher never gets
/// the owner's address.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Posted {
    #[serde(flatten)]
    pub pack: Pack,
    /// As the owner gave it.
    pub link: String,
    pub posted_by: String,
    #[serde(with = "time::serde::rfc3339")]
    pub posted_at: OffsetDateTime,
}

/// Why a pack was refused.
#[derive(Debug, PartialEq, Eq)]
pub enum Refusal {
    /// This field is empty or longer than [`MAX_TEXT`].
    Text(&'static str),
    AuthorPage,
    Link,
    FileName,
    Size,
    Checksum,
}

impl Refusal {
    pub fn message(&self) -> String {
        match self {
            Self::Text(field) => format!("the {field} has 1 to {MAX_TEXT} characters"),
            Self::AuthorPage => "the author's page must be an https address, or empty".to_owned(),
            Self::Link => {
                "the link must be a Google Drive file's sharing link or a file's https address"
                    .to_owned()
            }
            Self::FileName => {
                "the file name must end in .zip and have only letters (A to Z), digits, spaces and . _ - ( )".to_owned()
            }
            Self::Size => format!("the size is 1 to {MAX_BYTES} bytes"),
            Self::Checksum => "the SHA-256 has 64 hexadecimal digits".to_owned(),
        }
    }
}

/// Where a link's file is and the page to open in a browser.
#[derive(Debug, PartialEq, Eq)]
struct Addresses {
    url: String,
    page: String,
}

/// An https address without a user name or password in it.
fn https(link: &str) -> Option<Url> {
    if link.chars().count() > MAX_LINK {
        return None;
    }
    let url = Url::parse(link).ok()?;
    let plain = url.scheme() == "https" && url.username().is_empty() && url.password().is_none();
    (plain && url.host_str().is_some()).then_some(url)
}

/// Google Drive's sharing link shows a page; its file is at another address,
/// which `confirm` lets a large one ("can't scan for viruses") through. Any
/// other https link is the file's own.
fn addresses(link: &str) -> Option<Addresses> {
    let url = https(link)?;
    let host = url.host_str()?;
    if !matches!(
        host,
        "drive.google.com" | "docs.google.com" | "drive.usercontent.google.com"
    ) {
        return Some(Addresses {
            url: url.to_string(),
            page: url.to_string(),
        });
    }
    // https://drive.google.com/file/d/<id>/view?usp=... or ...?id=<id>
    let mut parts = url.path_segments()?.skip_while(|part| *part != "d");
    let id = match parts.nth(1) {
        Some(id) => id.to_owned(),
        None => url
            .query_pairs()
            .find(|(name, _)| name == "id")
            .map(|(_, id)| id.into_owned())?,
    };
    let known = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
    if id.len() < 10 || !id.chars().all(known) {
        return None;
    }
    Some(Addresses {
        url: format!(
            "https://drive.usercontent.google.com/download?id={id}&export=download&confirm=t"
        ),
        page: format!("https://drive.google.com/file/d/{id}/view"),
    })
}

/// A file name every system takes. The launcher has the same rule
/// (SafePackFileName) and shows no pack with another name.
fn file_name_fits(name: &str) -> bool {
    let stem = match name.len().checked_sub(4) {
        Some(at) if name.is_char_boundary(at) && name[at..].eq_ignore_ascii_case(".zip") => {
            &name[..at]
        }
        _ => return false,
    };
    let known = |c: char| c.is_ascii_alphanumeric() || " ._-()".contains(c);
    // Names Windows keeps for devices, with any ending.
    let device = stem.split('.').next().unwrap_or_default().to_lowercase();
    let numbered = |start| {
        device
            .strip_prefix(start)
            .is_some_and(|n: &str| n.len() == 1 && n.chars().all(|c| c.is_ascii_digit()))
    };
    name.len() <= MAX_TEXT
        && !stem.is_empty()
        && !name.starts_with(['.', ' '])
        && name.chars().all(known)
        && !["con", "prn", "aux", "nul"].contains(&device.as_str())
        && !numbered("com")
        && !numbered("lpt")
}

fn check(form: &Form) -> Result<Form, Refusal> {
    let text = |value: &str, field| {
        let value = value.trim();
        let fits = !value.is_empty()
            && value.chars().count() <= MAX_TEXT
            && !value.contains(char::is_control);
        fits.then(|| value.to_owned()).ok_or(Refusal::Text(field))
    };
    let checked = Form {
        name: text(&form.name, "name")?,
        author: text(&form.author, "author")?,
        author_page: match form.author_page.trim() {
            "" => String::new(),
            page => https(page).ok_or(Refusal::AuthorPage)?.to_string(),
        },
        link: form.link.trim().to_owned(),
        file_name: form.file_name.trim().to_owned(),
        bytes: form.bytes,
        sha256: form.sha256.trim().to_ascii_lowercase(),
    };
    if addresses(&checked.link).is_none() {
        return Err(Refusal::Link);
    }
    if !file_name_fits(&checked.file_name) {
        return Err(Refusal::FileName);
    }
    if !(1..=MAX_BYTES).contains(&checked.bytes) {
        return Err(Refusal::Size);
    }
    if checked.sha256.len() != 64 || !checked.sha256.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(Refusal::Checksum);
    }
    Ok(checked)
}

struct Row {
    id: i64,
    name: String,
    author: String,
    author_page: Option<String>,
    link: String,
    file_name: String,
    bytes: i64,
    sha256: String,
    posted_by: String,
    posted_at: OffsetDateTime,
}

impl Row {
    /// None for a link this version no longer takes.
    fn posted(self) -> Option<Posted> {
        let Addresses { url, page } = addresses(&self.link)?;
        Some(Posted {
            pack: Pack {
                id: self.id,
                name: self.name,
                author: self.author,
                author_page: self.author_page,
                file_name: self.file_name,
                url,
                page,
                bytes: self.bytes,
                sha256: self.sha256,
            },
            link: self.link,
            posted_by: self.posted_by,
            posted_at: self.posted_at,
        })
    }
}

/// The pack launchers offer now: the newest, unless it was removed.
pub async fn current(pool: &PgPool) -> Result<Option<Posted>, sqlx::Error> {
    let row = sqlx::query_as!(
        Row,
        "SELECT id, name, author, author_page, link, file_name, bytes, sha256, posted_by, posted_at
         FROM texture_packs
         WHERE id = (SELECT max(id) FROM texture_packs) AND removed_at IS NULL"
    )
    .fetch_optional(pool)
    .await?;
    Ok(row.and_then(Row::posted))
}

/// Sets the pack for the owner `by`, in place of the one before.
pub async fn post(
    pool: &PgPool,
    form: &Form,
    by: &str,
) -> Result<Result<(), Refusal>, sqlx::Error> {
    let form = match check(form) {
        Ok(form) => form,
        Err(refusal) => return Ok(Err(refusal)),
    };
    sqlx::query!(
        "INSERT INTO texture_packs (name, author, author_page, link, file_name, bytes, sha256, posted_by)
         VALUES ($1, $2, NULLIF($3, ''), $4, $5, $6, $7, $8)",
        form.name,
        form.author,
        form.author_page,
        form.link,
        form.file_name,
        form.bytes,
        form.sha256,
        by
    )
    .execute(pool)
    .await?;
    Ok(Ok(()))
}

/// Removes the pack for the owner `by`: launchers offer none. False when none
/// was offered.
pub async fn remove(pool: &PgPool, by: &str) -> Result<bool, sqlx::Error> {
    let removed = sqlx::query!(
        "UPDATE texture_packs SET removed_at = now(), removed_by = $1
         WHERE id = (SELECT max(id) FROM texture_packs) AND removed_at IS NULL",
        by
    )
    .execute(pool)
    .await?;
    Ok(removed.rows_affected() > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    const OWNER: &str = "owner@example.com";
    const DRIVE: &str = "https://drive.google.com/file/d/1AbC_dEf-GhIjKl/view?usp=drive_link";

    fn form() -> Form {
        Form {
            name: " HD textures ".into(),
            author: "Someone".into(),
            author_page: " https://www.youtube.com/@someone ".into(),
            link: DRIVE.into(),
            file_name: "R4Q.zip".into(),
            bytes: 576_091_163,
            sha256: "AB".repeat(32),
        }
    }

    #[test]
    fn a_drive_link_becomes_the_files_address() {
        let drive = Addresses {
            url: "https://drive.usercontent.google.com/download?id=1AbC_dEf-GhIjKl&export=download&confirm=t"
                .into(),
            page: "https://drive.google.com/file/d/1AbC_dEf-GhIjKl/view".into(),
        };
        for link in [
            DRIVE,
            "https://drive.google.com/file/d/1AbC_dEf-GhIjKl",
            "https://drive.google.com/open?id=1AbC_dEf-GhIjKl",
            "https://drive.google.com/uc?export=download&id=1AbC_dEf-GhIjKl",
            &drive.url,
            &drive.page,
        ] {
            assert_eq!(addresses(link).as_ref(), Some(&drive), "{link}");
        }
        let other = "https://example.org/packs/R4Q.zip?v=2";
        assert_eq!(
            addresses(other),
            Some(Addresses {
                url: other.into(),
                page: other.into()
            })
        );
        for link in [
            "",
            "R4Q.zip",
            "http://example.org/R4Q.zip",
            "file:///etc/passwd",
            "https://user:secret@example.org/R4Q.zip",
            "https://drive.google.com/drive/folders/1AbC_dEf-GhIjKl",
            "https://drive.google.com/file/d//view",
            "https://drive.google.com/file/d/1AbC%26dEf-GhIjKl/view",
        ] {
            assert_eq!(addresses(link), None, "{link}");
        }
        let long = format!("https://example.org/{}", "x".repeat(MAX_LINK));
        assert_eq!(addresses(&long), None);
    }

    #[test]
    fn a_file_name_stays_in_its_folder() {
        for name in ["R4Q.zip", "HD pack (v2).ZIP", "com.zip", "R4Q_1.0-b.zip"] {
            assert!(file_name_fits(name), "{name}");
        }
        for name in [
            "",
            ".zip",
            " .zip",
            ".R4Q.zip",
            "R4Q",
            "R4Q.exe",
            "../R4Q.zip",
            "a\\R4Q.zip",
            "C:R4Q.zip",
            "a|b.zip",
            "a\nb.zip",
            "ü",
            "Fußball.zip",
            "con.zip",
            "LPT1.v2.zip",
        ] {
            assert!(!file_name_fits(name), "{name}");
        }
        assert!(!file_name_fits(&format!("{}.zip", "x".repeat(MAX_TEXT))));
    }

    #[sqlx::test]
    async fn the_newest_pack_is_offered_until_it_is_removed(pool: PgPool) {
        assert_eq!(current(&pool).await.unwrap(), None);
        assert!(!remove(&pool, OWNER).await.unwrap(), "none to remove");

        post(&pool, &form(), OWNER).await.unwrap().unwrap();
        let first = current(&pool).await.unwrap().unwrap();
        assert_eq!(first.pack.name, "HD textures", "trimmed");
        assert_eq!(first.pack.sha256, "ab".repeat(32), "in small letters");
        assert_eq!(first.link, DRIVE);
        assert_eq!(
            first.pack.author_page.as_deref(),
            Some("https://www.youtube.com/@someone")
        );
        assert_eq!(first.posted_by, OWNER);

        let newer = Form {
            bytes: 7,
            author_page: " ".into(),
            ..form()
        };
        post(&pool, &newer, OWNER).await.unwrap().unwrap();
        let second = current(&pool).await.unwrap().unwrap();
        assert!(second.pack.id > first.pack.id);
        assert_eq!(second.pack.bytes, 7);
        assert_eq!(second.pack.author_page, None, "none given");

        // Removed: the older one doesn't come back.
        assert!(remove(&pool, OWNER).await.unwrap());
        assert_eq!(current(&pool).await.unwrap(), None);
    }

    #[sqlx::test]
    async fn a_pack_that_cannot_be_checked_is_refused(pool: PgPool) {
        let refused = |form: Form| {
            let pool = pool.clone();
            async move { post(&pool, &form, OWNER).await.unwrap().err() }
        };
        let blank = Form {
            author: "  ".into(),
            ..form()
        };
        assert_eq!(refused(blank).await, Some(Refusal::Text("author")));
        for page in [
            "youtube.com/@someone",
            "http://example.org",
            "javascript:alert(1)",
            "https://user:secret@example.org",
        ] {
            let form = Form {
                author_page: page.into(),
                ..form()
            };
            assert_eq!(refused(form).await, Some(Refusal::AuthorPage), "{page}");
        }
        let link = Form {
            link: "http://example.org/R4Q.zip".into(),
            ..form()
        };
        assert_eq!(refused(link).await, Some(Refusal::Link));
        let folder = Form {
            file_name: "../R4Q.zip".into(),
            ..form()
        };
        assert_eq!(refused(folder).await, Some(Refusal::FileName));
        for bytes in [0, -1, MAX_BYTES + 1] {
            assert_eq!(refused(Form { bytes, ..form() }).await, Some(Refusal::Size));
        }
        for sha256 in ["", "abc", &"g".repeat(64)] {
            let sha256 = sha256.to_owned();
            assert_eq!(
                refused(Form { sha256, ..form() }).await,
                Some(Refusal::Checksum)
            );
        }
        assert_eq!(current(&pool).await.unwrap(), None);
    }
}
