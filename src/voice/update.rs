use super::workspace::{Workspace, invalid};
use crate::{Output, auth};
use anyhow::Result;
use clap::Args;
use reqwest::blocking::{Client, RequestBuilder, multipart::Form};
use serde_json::{Value, json};
use std::path::PathBuf;

#[derive(Args)]
pub(crate) struct Update {
    #[arg(value_parser=crate::parse_id)]
    id: String,
    /// Set the voice name
    #[arg(long)]
    title: Option<String>,
    /// Replace the description (an empty string clears it)
    #[arg(long)]
    description: Option<String>,
    /// Replace the voice's cover with a local image
    #[arg(long)]
    cover: Option<PathBuf>,
    /// Use unlist to allow anyone with the link to access the voice
    #[arg(long,value_parser=["private","unlist"])]
    visibility: Option<String>,
    /// Replace all tags (repeat for multiple tags)
    #[arg(long = "tag", value_name = "TAG")]
    tags: Vec<String>,
    /// Remove all tags
    #[arg(long, conflicts_with = "tags")]
    clear_tags: bool,
    #[command(flatten)]
    target: Workspace,
}

impl Update {
    fn request(&self, client: &Client, issuer: &str) -> Result<RequestBuilder> {
        if self.title.as_ref().is_some_and(|v| v.trim().is_empty()) {
            return Err(invalid("Use a nonempty voice title."));
        }
        if self.tags.iter().any(|v| v.trim().is_empty()) {
            return Err(invalid(
                "Each --tag must be nonempty. Use --clear-tags to remove all tags.",
            ));
        }
        let values = [
            ("title", &self.title),
            ("description", &self.description),
            ("visibility", &self.visibility),
        ]
        .into_iter()
        .filter_map(|(k, v)| v.as_ref().map(|v| (k, v)));
        let req = client.patch(format!("{issuer}/model/{}", self.id));
        // Omitted tags must stay omitted. Reading them back first can overwrite
        // another editor's change. A multipart form uses one empty field to clear.
        if let Some(path) = &self.cover {
            let mut form = Form::new();
            for (name, v) in values {
                form = form.text(name, v.clone());
            }
            for tag in &self.tags {
                form = form.text("tags", tag.clone());
            }
            if self.clear_tags {
                form = form.text("tags", "");
            }
            return Ok(req.multipart(super::workspace::add_cover(form, path)?));
        }
        let mut fields: serde_json::Map<String, Value> =
            values.map(|(k, v)| (k.to_owned(), json!(v))).collect();
        if self.clear_tags || !self.tags.is_empty() {
            fields.insert("tags".into(), json!(self.tags));
        }
        if fields.is_empty() {
            return Err(invalid("Specify at least one voice field to update."));
        }
        Ok(req.json(&Value::Object(fields)))
    }
}

pub(super) fn execute(args: Update, client: &Client, issuer: &str) -> Result<Output> {
    let req = args.request(client, issuer)?;
    let req = args
        .target
        .authorize(req, &args.target.key("models:write")?);
    auth::send_once(
        req,
        "Update voice",
        &format!(
            "Check the voice with '{}' before retrying.",
            args.target.command(&format!("get {} --mine", args.id))
        ),
    )?;
    Ok(Output::new(
        json!({"id":args.id,"status":"updated"}),
        format!("Updated voice {}", args.id),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    use reqwest::blocking::Client;
    use std::fs;
    use std::thread;
    use std::time::Duration;
    use tiny_http::{Response, Server};

    const ID: &str = "0123456789abcdef0123456789abcdef";

    fn parse_update(args: &[&str]) -> Result<RequestBuilder> {
        let cli = crate::Cli::try_parse_from(
            ["fa", "voice", "update", ID, "--use-api-key"]
                .into_iter()
                .chain(args.iter().copied()),
        )?;
        let crate::Command::Voice {
            action: crate::voice::Action::Update(update),
        } = cli.command
        else {
            unreachable!()
        };
        let client = Client::builder().no_proxy().build().unwrap();
        let req = update.request(&client, "http://127.0.0.1")?;
        Ok(update.target.authorize(req, "fixture-key"))
    }

    fn send_single_patch(call: RequestBuilder) -> (String, Vec<u8>) {
        let server = Server::http("127.0.0.1:0").unwrap();
        let (client, request) = call.build_split();
        let mut request = request.unwrap();
        assert_eq!(request.headers()["Authorization"], "Bearer fixture-key");
        request
            .url_mut()
            .set_port(Some(server.server_addr().to_ip().unwrap().port()))
            .unwrap();
        thread::scope(|scope| {
            let receiver = scope.spawn(|| {
                let mut req = server
                    .recv_timeout(Duration::from_secs(3))
                    .unwrap()
                    .expect("expected single PATCH request");
                assert_eq!(req.method().as_str(), "PATCH");
                assert_eq!(req.url(), format!("/model/{ID}"));
                let content_type = req
                    .headers()
                    .iter()
                    .find(|h| h.field.equiv("Content-Type"))
                    .map(|h| h.value.as_str().to_owned())
                    .unwrap_or_default();
                let mut body = Vec::new();
                req.as_reader().read_to_end(&mut body).unwrap();
                req.respond(Response::empty(204)).unwrap();
                (content_type, body)
            });
            client.execute(request).unwrap();
            let received = receiver.join().unwrap();
            assert!(
                server.try_recv().unwrap().is_none(),
                "must not send a second request"
            );
            received
        })
    }

    #[test]
    fn clear_tags_alone_and_with_metadata_sends_single_patch() {
        let standalone = parse_update(&["--clear-tags"]).unwrap();
        let (ct, body) = send_single_patch(standalone);
        assert!(ct.starts_with("application/json"), "{ct}");
        assert_eq!(
            serde_json::from_slice::<Value>(&body).unwrap(),
            json!({"tags": []})
        );

        let combined = parse_update(&[
            "--title",
            "Narrator",
            "--description",
            "Warm voice",
            "--visibility",
            "unlist",
            "--clear-tags",
        ])
        .unwrap();
        let (ct, body) = send_single_patch(combined);
        assert!(ct.starts_with("application/json"), "{ct}");
        assert_eq!(
            serde_json::from_slice::<Value>(&body).unwrap(),
            json!({
                "title": "Narrator",
                "description": "Warm voice",
                "visibility": "unlist",
                "tags": []
            })
        );
    }

    #[test]
    fn clear_tags_with_cover_sends_empty_multipart_tags_in_single_patch() {
        let dir = tempfile::tempdir().unwrap();
        let cover = dir.path().join("cover.png");
        fs::write(&cover, b"png-bytes").unwrap();
        let path = cover.to_str().unwrap();

        let call = parse_update(&[
            "--title",
            "Narrator",
            "--description",
            "Updated",
            "--cover",
            path,
            "--clear-tags",
        ])
        .unwrap();
        let (ct, body) = send_single_patch(call);
        assert!(ct.starts_with("multipart/form-data"), "{ct}");
        let text = String::from_utf8_lossy(&body);
        assert!(text.contains("name=\"title\"\r\n\r\nNarrator\r\n"));
        assert!(text.contains("name=\"description\"\r\n\r\nUpdated\r\n"));
        assert!(text.contains("name=\"cover_image\"") && text.contains("png-bytes"));
        assert!(text.contains("name=\"tags\"\r\n\r\n\r\n"), "{text}");
        assert_eq!(text.matches("name=\"tags\"").count(), 1);
    }

    #[test]
    fn omitted_tags_are_not_backfilled_and_keep_existing_tags() {
        let dir = tempfile::tempdir().unwrap();
        let cover = dir.path().join("cover.png");
        fs::write(&cover, b"png-bytes").unwrap();
        let path = cover.to_str().unwrap();

        let json_only = parse_update(&["--title", "Renamed"]).unwrap();
        let (ct, body) = send_single_patch(json_only);
        assert!(ct.starts_with("application/json"), "{ct}");
        let parsed: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(parsed, json!({"title": "Renamed"}));
        assert!(parsed.get("tags").is_none());

        let with_cover = parse_update(&["--description", "New", "--cover", path]).unwrap();
        let (ct, body) = send_single_patch(with_cover);
        assert!(ct.starts_with("multipart/form-data"), "{ct}");
        let text = String::from_utf8_lossy(&body);
        assert!(text.contains("name=\"description\"\r\n\r\nNew\r\n"));
        assert!(text.contains("name=\"cover_image\""));
        assert!(!text.contains("name=\"tags\""), "{text}");
    }

    #[test]
    fn repeated_tags_and_conflicts_behave_as_expected() {
        let dir = tempfile::tempdir().unwrap();
        let cover = dir.path().join("cover.png");
        fs::write(&cover, b"png-bytes").unwrap();
        let path = cover.to_str().unwrap();

        let repeated_json = parse_update(&["--tag", "calm", "--tag", "warm"]).unwrap();
        let (_, body) = send_single_patch(repeated_json);
        assert_eq!(
            serde_json::from_slice::<Value>(&body).unwrap(),
            json!({"tags": ["calm", "warm"]})
        );

        let repeated_multipart =
            parse_update(&["--cover", path, "--tag", "calm", "--tag", "warm"]).unwrap();
        let (ct, body) = send_single_patch(repeated_multipart);
        assert!(ct.starts_with("multipart/form-data"), "{ct}");
        let text = String::from_utf8_lossy(&body);
        assert!(text.contains("name=\"tags\"\r\n\r\ncalm\r\n"));
        assert!(text.contains("name=\"tags\"\r\n\r\nwarm\r\n"));
        assert_eq!(text.matches("name=\"tags\"").count(), 2);

        for invalid_args in [
            &["--clear-tags", "--tag", "calm"][..],
            &["--tag", ""],
            &["--tag", "   "],
            &["--title", "   "],
            &[],
        ] {
            assert!(parse_update(invalid_args).is_err(), "{invalid_args:?}");
        }
    }

    #[test]
    fn update_preserves_workspace_and_visibility_in_one_request() {
        let workspace = "aabbccddeeff00112233445566778899";
        let request = parse_update(&[
            "--workspace",
            workspace,
            "--visibility",
            "unlist",
            "--tag",
            "night",
        ])
        .unwrap()
        .build()
        .unwrap();
        assert_eq!(request.headers()["X-Workspace-Id"], workspace);
        assert_eq!(request.url().path(), format!("/model/{ID}"));
        let body: Value =
            serde_json::from_slice(request.body().unwrap().as_bytes().unwrap()).unwrap();
        assert_eq!(body, json!({"visibility":"unlist","tags":["night"]}));
        assert!(parse_update(&["--visibility", "public"]).is_err());
    }
}
