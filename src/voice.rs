use crate::terminal::one_line;
use crate::valid_id;
mod design;
mod training;
mod update;
mod workspace;

use crate::{Output, auth, failure};
use anyhow::{Context, Result, ensure};
use clap::Subcommand;
use design::Design;
use reqwest::{StatusCode, blocking::Client};
use serde::{Deserialize, Serialize};
use serde_json::json;
use training::Wait;
use update::Update;
use workspace::{Create, Delete, Lookup};

const DESIGN_EXAMPLE: &str = r#"Save a designed voice and use it for a new line (shell with jq):
  fishaudio voice design "A warm Mandarin narrator" --language zh --text "早上好。" -o candidate.wav --json > design.json
  fishaudio voice create --from-design design.json --title "中文旁白" --wait --json > voice.json
  fishaudio tts "今天我们去海边散步。" --voice "$(jq -er .id voice.json)"

Keep the WAV and JSON receipt together. The receipt includes your design prompt.
By default, create saves a private voice with the prompt as its description. Use --description to override it.
The selected audio is the default preview unless you pass --no-sample.
Without jq, read id from voice.json and pass its value to --voice.

Clone a recording and wait for training:
  fa voice create --title Narrator --audio sample.wav --wait --json
If training is interrupted, use 'fa voice wait ID'. Check 'fa voice list --mine' before repeating a create request."#;

#[derive(Subcommand)]
pub(super) enum Action {
    /// Browse public voices or search your workspace with --mine
    #[command(
        after_long_help = "Find a voice and synthesize with its ID:\n  fa voice list --language zh --page-size 3 --json\n  fa voice list --source pvc --source licensed --sort-by created_at --json\n  fa voice list --author-id AUTHOR_ID --query narrator --page 1 --page-size 10 --json\n  fa tts '你好' --voice VOICE_ID -o greeting.mp3\nUse an id from items[].id in the list response."
    )]
    List {
        #[command(flatten)]
        lookup: Lookup,
        /// Search voice titles, descriptions and tags
        #[arg(long)]
        query: Option<String>,
        /// Filter public voices by author ID (cannot be combined with --mine)
        #[arg(long, conflicts_with = "mine")]
        author_id: Option<String>,
        /// Filter by language code, e.g. zh or en
        #[arg(long)]
        language: Option<String>,
        /// Match any of these public voice sources (repeat for more)
        #[arg(long = "source", conflicts_with = "mine", value_parser = ["pvc", "licensed", "voice_design", "normal"])]
        sources: Vec<String>,
        /// Filter voices by tag (repeat for multiple tags)
        #[arg(long = "tag")]
        tags: Vec<String>,
        /// Sort public results
        #[arg(long, conflicts_with = "mine", value_parser = ["score", "task_count", "created_at"])]
        sort_by: Option<String>,
        /// Filter voices by title language code
        #[arg(long)]
        title_language: Option<String>,
        /// Restrict public results to licensed voices (independent of --source)
        #[arg(long, conflicts_with = "mine")]
        licensed: bool,
        /// Restrict workspace results by visibility
        #[arg(long, requires = "mine", value_parser = ["public", "unlist", "private"])]
        visibility: Option<String>,
        /// Page number, starting at 1
        #[arg(long, default_value_t = 1)]
        page: u32,
        /// Voices per page (1 to 100)
        #[arg(long, default_value_t = 10)]
        page_size: u32,
    },
    /// Show a public voice or a workspace voice with --mine
    Get {
        /// Speaker ID from fa voice list, or fa voice list --mine for a workspace
        id: String,
        #[command(flatten)]
        lookup: Lookup,
    },
    /// Clone recordings or save a Voice Design candidate (private by default)
    #[command(after_long_help = DESIGN_EXAMPLE)]
    Create(Create),
    /// Wait for a workspace voice to finish training without creating it again
    Wait(Wait),
    /// Edit a voice's title, description, tags, cover or visibility
    #[command(
        after_help = "Fields you omit stay unchanged. Repeat --tag to replace all tags or use --clear-tags to remove them.
Example: fa voice update VOICE_ID --title Narrator --tag narration --json"
    )]
    Update(Update),
    /// Permanently delete a voice from the selected workspace
    Delete(Delete),
    /// Design one voice from a description and preview or save its WAV
    #[command(after_long_help = DESIGN_EXAMPLE)]
    Design(Design),
}

#[derive(Deserialize, Serialize)]
struct Voice {
    #[serde(rename(deserialize = "_id"), alias = "id")]
    id: String,
    title: String,
    languages: Vec<String>,
    description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    visibility: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source: Option<String>,
    tags: Vec<String>,
    author: Author,
    state: String,
    #[serde(rename = "type")]
    kind: String,
}

#[derive(Deserialize, Serialize)]
struct Author {
    #[serde(default, alias = "_id", skip_serializing_if = "Option::is_none")]
    id: Option<String>,
    nickname: String,
}

#[derive(Deserialize)]
struct Page {
    items: Vec<Voice>,
    has_more: Option<bool>,
    total: u64,
    total_is_exact: bool,
}

impl Voice {
    fn title(&self) -> String {
        let title = one_line(&self.title);
        if title.is_empty() {
            "(untitled)".to_owned()
        } else {
            title
        }
    }

    fn details(&self) -> String {
        let mut lines = vec![self.title(), format!("ID: {}", self.id)];
        for (label, value) in [
            ("Author", self.author.nickname.as_str()),
            ("Author ID", self.author.id.as_deref().unwrap_or("")),
            ("Languages", &self.languages.join(", ")),
            ("Tags", &self.tags.join(", ")),
            ("Source", self.source.as_deref().unwrap_or("")),
            ("Visibility", self.visibility.as_deref().unwrap_or("")),
            ("Type", &self.kind),
            ("State", &self.state),
            ("Description", &self.description),
        ] {
            let clean = one_line(value);
            if !clean.is_empty() {
                lines.push(format!("{label}: {clean}"));
            }
        }
        lines.join("\n")
    }
}

pub(super) fn execute(action: Action, json_mode: bool) -> Result<Output> {
    fetch(action, &auth::http()?, auth::ISSUER, json_mode)
}

fn fetch(action: Action, client: &Client, issuer: &str, json_mode: bool) -> Result<Output> {
    match action {
        Action::List {
            lookup,
            query,
            author_id,
            language,
            sources,
            tags,
            sort_by,
            title_language,
            licensed,
            visibility,
            page,
            page_size,
        } => {
            if page == 0 || !(1..=100).contains(&page_size) {
                return Err(failure(
                    "invalid_input",
                    2,
                    "Use --page 1 or greater and --page-size between 1 and 100.",
                ));
            }
            if (lookup.mine
                && (author_id.is_some() || !sources.is_empty() || sort_by.is_some() || licensed))
                || (!lookup.mine && visibility.is_some())
            {
                return Err(failure(
                    "invalid_input",
                    2,
                    "Use --visibility with --mine. Filters --author-id, --source, --licensed and --sort-by are public only.",
                ));
            }
            let mut request = client
                .get(lookup.endpoint(issuer)?)
                .query(&[("page_number", page), ("page_size", page_size)]);
            for (key, value) in [
                ("title", query),
                ("author_id", author_id),
                ("language", language),
                ("sort_by", sort_by),
                ("title_language", title_language),
                ("visibility", visibility),
            ] {
                if let Some(value) = value {
                    if value.trim().is_empty() {
                        return Err(failure(
                            "invalid_input",
                            2,
                            "Search, author and language filters must contain text.",
                        ));
                    }
                    request = request.query(&[(key, value.trim())]);
                }
            }
            if licensed {
                request = request.query(&[("licensed", true)]);
            }
            for source in sources {
                request = request.query(&[("source", source)]);
            }
            for tag in tags {
                if tag.trim().is_empty() {
                    return Err(failure("invalid_input", 2, "Tags must contain text."));
                }
                request = request.query(&[("tag", tag.trim())]);
            }
            let result: Page = auth::checked(lookup.authorize(request)?.send(), "List voices")?
                .json()
                .context("Invalid voice list response")?;
            let mut lines = Vec::new();
            for voice in &result.items {
                ensure!(valid_id(&voice.id), "Invalid voice ID in list response");
                lines.push(format!("{}  {}", voice.id, voice.title()));
            }
            if lines.is_empty() {
                lines.push(format!("No voices found on page {page}."));
            } else if result.has_more == Some(true) {
                lines.push(format!("More results: use --page {}", u64::from(page) + 1));
            }
            Ok(Output::new(
                json!({
                    "page":page, "page_size":page_size, "has_more":result.has_more,
                    "total":result.total, "total_is_exact":result.total_is_exact, "items":result.items
                }),
                lines.join("\n"),
            ))
        }
        Action::Get { id, lookup } => {
            if !valid_id(&id) {
                return Err(failure(
                    "invalid_input",
                    2,
                    "Use a 32-character hexadecimal voice ID from 'fa voice list'. For an engine, use 'fa models get ID'.",
                ));
            }
            let id = id.to_ascii_lowercase();
            let request = client.get(format!("{}/{id}", lookup.endpoint(issuer)?));
            let response = lookup.authorize(request)?.send();
            if let Ok(res) = &response
                && (res.status() == StatusCode::NOT_FOUND
                    || (!lookup.mine && res.status() == StatusCode::FORBIDDEN))
            {
                let meta = auth::extract_headers(res.headers());
                return Err(crate::failure_with_meta(
                    "voice_unavailable",
                    1,
                    if lookup.mine { "Voice unavailable in this workspace. Check the ID with 'fa voice list --mine'." } else { "Voice unavailable for public lookup. Check the ID with 'fa voice list'." }
                        .to_owned(),
                    Some(res.status().as_u16()),
                    meta.request_id,
                    meta.upstream_code,
                ));
            }
            let voice: Voice = auth::checked(response, "Get voice")?
                .json()
                .context("Invalid voice detail response")?;
            ensure!(voice.id == id, "Unexpected voice ID in detail response");
            Ok(Output::new(json!(voice), voice.details()))
        }
        Action::Create(args) => workspace::create(args, client, issuer, json_mode),
        Action::Wait(args) => args.execute(client, issuer, json_mode),
        Action::Update(args) => update::execute(args, client, issuer),
        Action::Delete(args) => workspace::delete(args, client, issuer),
        Action::Design(args) => design::execute(args, client, issuer, json_mode),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Failure;
    use std::{thread, time::Duration};
    use tiny_http::{Response, Server};
    use url::Url;

    const ID: &str = "0123456789abcdef0123456789abcdef";

    fn list(page: u32) -> Action {
        Action::List {
            lookup: Lookup::default(),
            query: Some("旁白 & calm".into()),
            author_id: None,
            language: Some("zh".into()),
            tags: vec![],
            sources: if page == 1 {
                vec!["pvc".into(), "licensed".into()]
            } else {
                vec![]
            },
            sort_by: None,
            title_language: None,
            licensed: false,
            visibility: None,
            page,
            page_size: 1,
        }
    }

    #[test]
    fn discover_and_inspect_a_voice_anonymously() {
        let server = Server::http("127.0.0.1:0").unwrap();
        let issuer = format!("http://{}", server.server_addr());
        let client = Client::builder().no_proxy().build().unwrap();
        let worker = thread::spawn(move || {
            let voice = json!({"_id": ID, "title":"Soft\nvoice", "description":"quiet\u{1b}[2J",
                "author":{"nickname":"example"}, "tags":["calm"], "languages":["zh"], "state":"trained", "type":"tts"});
            for page in 1..=5 {
                let r = server
                    .recv_timeout(Duration::from_secs(3))
                    .unwrap()
                    .unwrap();
                assert_eq!(r.method().as_str(), "GET");
                assert!(!r.headers().iter().any(|h| h.field.equiv("Authorization")));
                let url = Url::parse("http://localhost")
                    .unwrap()
                    .join(r.url())
                    .unwrap();
                let (data, status) = if page <= 2 {
                    assert_eq!(url.path(), "/model");
                    let q: std::collections::HashMap<_, _> = url.query_pairs().collect();
                    let sources: Vec<_> = url
                        .query_pairs()
                        .filter(|(k, _)| k == "source")
                        .map(|(_, v)| v.into_owned())
                        .collect();
                    assert_eq!(
                        sources,
                        if page == 1 {
                            vec!["pvc", "licensed"]
                        } else {
                            vec![]
                        }
                    );
                    assert_eq!(q["title"], "旁白 & calm");
                    assert_eq!(q["language"], "zh");
                    assert_eq!(q["page_number"], page.to_string());
                    assert_eq!(q["page_size"], "1");
                    let items = if page == 1 { vec![&voice] } else { vec![] };
                    (
                        json!({"items":items,"total":1,"has_more":false,"total_is_exact":true}),
                        200,
                    )
                } else {
                    assert_eq!(url.path(), format!("/model/{ID}"));
                    (
                        voice.clone(),
                        match page {
                            3 => 200,
                            4 => 404,
                            _ => 403,
                        },
                    )
                };
                r.respond(Response::from_string(data.to_string()).with_status_code(status))
                    .unwrap();
            }
        });
        let first = fetch(list(1), &client, &issuer, false).unwrap();
        assert_eq!(first.human, format!("{ID}  Soft voice"));
        assert_eq!(first.data["items"][0]["id"], ID);
        let empty = fetch(list(2), &client, &issuer, false).unwrap();
        assert!(empty.human.contains("No voices") && empty.data["items"] == json!([]));
        let get = || {
            fetch(
                Action::Get {
                    id: ID.to_uppercase(),
                    lookup: Lookup::default(),
                },
                &client,
                &issuer,
                false,
            )
        };
        let detail = get().unwrap();
        assert_eq!(detail.data, first.data["items"][0]);
        assert!(detail.human.contains("Languages: zh") && !detail.human.contains('\x1b'));
        for status in [404, 403] {
            let error = get().err().unwrap();
            let failure = error.downcast_ref::<Failure>().unwrap();
            assert_eq!((failure.0, failure.3), ("voice_unavailable", Some(status)));
        }
        worker.join().unwrap();
    }

    #[test]
    fn workspace_filters_reach_the_authenticated_list() {
        use clap::Parser;

        // Keep the fixture key out of the test runner's shared environment.
        const CHILD: &str = "FA_TEST_WORKSPACE_FILTERS";
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "voice::tests::workspace_filters_reach_the_authenticated_list",
                ])
                .env(CHILD, "1")
                .env("FISH_API_KEY", "local-fixture")
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
            assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
            return;
        }
        let server = Server::http("127.0.0.1:0").unwrap();
        let issuer = format!("http://{}", server.server_addr());
        let worker =
            thread::spawn(move || {
                let r = server
                    .recv_timeout(Duration::from_secs(5))
                    .unwrap()
                    .unwrap();
                let url = Url::parse(&format!("http://localhost{}", r.url())).unwrap();
                assert_eq!(url.path(), "/oauth/cli/voices");
                let q: std::collections::HashMap<_, _> = url.query_pairs().collect();
                assert_eq!(q["title_language"], "en");
                assert_eq!(q["language"], "ja");
                assert_eq!(q["visibility"], "private");
                assert_eq!(q["tag"], "soft");
                assert!(!q.contains_key("licensed"));
                assert!(
                    r.headers()
                        .iter()
                        .any(|h| h.field.equiv("X-Workspace-Id") && h.value.as_str() == ID)
                );
                assert!(r.headers().iter().any(|h| h.field.equiv("Authorization")
                    && h.value.as_str() == "Bearer local-fixture"));
                r.respond(Response::from_string(
                    r#"{"items":[],"total":0,"has_more":false,"total_is_exact":true}"#,
                ))
                .unwrap();
            });
        let crate::Command::Voice { action } = crate::Cli::try_parse_from([
            "fa",
            "voice",
            "list",
            "--mine",
            "--use-api-key",
            "--workspace",
            ID,
            "--tag",
            "soft",
            "--title-language",
            "en",
            "--language",
            "ja",
            "--visibility",
            "private",
        ])
        .unwrap()
        .command
        else {
            unreachable!()
        };
        let client = Client::builder().no_proxy().build().unwrap();
        fetch(action, &client, &issuer, true).unwrap();
        worker.join().unwrap();
    }

    #[test]
    fn author_id_combines_with_title_sources_and_pagination_and_conflicts_with_mine() {
        use clap::Parser;
        assert!(
            crate::Cli::try_parse_from([
                "fa",
                "voice",
                "list",
                "--mine",
                "--author-id",
                "d8b0991f96b44e489422ca2ddf0bd31d"
            ])
            .is_err()
        );
        let server = Server::http("127.0.0.1:0").unwrap();
        let issuer = format!("http://{}", server.server_addr());
        let client = Client::builder().no_proxy().build().unwrap();
        let author = "d8b0991f96b44e489422ca2ddf0bd31d";
        let worker = thread::spawn(move || {
            let r = server
                .recv_timeout(Duration::from_secs(3))
                .unwrap()
                .unwrap();
            assert_eq!(r.method().as_str(), "GET");
            let url = Url::parse("http://localhost")
                .unwrap()
                .join(r.url())
                .unwrap();
            assert_eq!(url.path(), "/model");
            let q: std::collections::HashMap<_, _> = url.query_pairs().collect();
            assert_eq!(q["author_id"], author);
            assert_eq!(q["title"], "Shared Title");
            assert_eq!(q["licensed"], "true");
            assert_eq!(q["title_language"], "en");
            assert_eq!(
                url.query_pairs()
                    .filter(|(k, _)| k == "tag")
                    .map(|(_, v)| v)
                    .collect::<Vec<_>>(),
                ["calm", "soft"]
            );
            assert_eq!(q["page_number"], "2");
            assert_eq!(q["page_size"], "5");
            let sources: Vec<_> = url
                .query_pairs()
                .filter(|(k, _)| k == "source")
                .map(|(_, v)| v.into_owned())
                .collect();
            assert_eq!(sources, vec!["pvc", "voice_design"]);
            let voice = json!({
                "_id": ID,
                "title": "Shared Title",
                "description": "Demo",
                "author": {"_id": author, "nickname": "Studio"},
                "tags": ["narration"],
                "languages": ["en"],
                "state": "trained",
                "type": "tts"
            });
            r.respond(Response::from_string(
                json!({"items": [voice], "total": 6, "has_more": false, "total_is_exact": true})
                    .to_string(),
            ))
            .unwrap();
        });
        let crate::Command::Voice { action } = crate::Cli::try_parse_from([
            "fa",
            "voice",
            "list",
            "--author-id",
            &format!(" {author} "),
            "--query",
            "Shared Title",
            "--licensed",
            "--title-language",
            "en",
            "--tag",
            "calm",
            "--tag",
            "soft",
            "--source",
            "pvc",
            "--source",
            "voice_design",
            "--page",
            "2",
            "--page-size",
            "5",
        ])
        .unwrap()
        .command
        else {
            unreachable!()
        };
        let out = fetch(action, &client, &issuer, true).unwrap();
        worker.join().unwrap();
        assert_eq!(out.data["page"], 2);
        assert_eq!(out.data["page_size"], 5);
        assert_eq!(out.data["items"][0]["author"]["id"], author);
        assert_eq!(out.data["items"][0]["author"]["nickname"], "Studio");

        // Blank author_id and mine+author_id fail before any network request.
        let mut mine_lookup = Lookup::default();
        mine_lookup.mine = true;
        for bad in [
            Action::List {
                lookup: Lookup::default(),
                query: None,
                author_id: Some("   ".into()),
                language: None,
                sources: vec![],
                tags: vec![],
                sort_by: None,
                title_language: None,
                licensed: false,
                visibility: None,
                page: 1,
                page_size: 10,
            },
            Action::List {
                lookup: mine_lookup,
                query: None,
                author_id: Some(author.into()),
                language: None,
                sources: vec![],
                tags: vec![],
                sort_by: None,
                title_language: None,
                licensed: false,
                visibility: None,
                page: 1,
                page_size: 10,
            },
        ] {
            let err = fetch(bad, &client, &issuer, true).err().unwrap();
            assert_eq!(err.downcast_ref::<Failure>().unwrap().0, "invalid_input");
        }
    }
}
