use crate::{Failure, Output, auth, failure};
use anyhow::{Context, Result};
use clap::Subcommand;
use reqwest::blocking::{Client, Response};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::io::{BufRead, BufReader, Write};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[derive(clap::Args)]
#[command(args_conflicts_with_subcommands = true, subcommand_negates_reqs = true)]
pub(crate) struct Args {
    /// Amount of API credit in USD (1.00 to 10000.00)
    #[arg(long, required = true, value_parser = parse_amount)]
    amount: Option<String>,
    /// Print the payment link and order reference immediately, then exit
    #[arg(long)]
    no_wait: bool,
    /// Repeat a previous checkout creation with the same amount and request ID
    #[arg(long, value_parser = parse_request_id)]
    request_id: Option<String>,
    #[command(subcommand)]
    action: Option<Action>,
}

#[derive(Subcommand)]
enum Action {
    /// Check a previous order or resume waiting for it
    Status {
        #[arg(value_parser = parse_reference)]
        reference: String,
        /// Wait until the order is credited, expires or fails
        #[arg(long)]
        wait: bool,
    },
}

fn parse_amount(input: &str) -> Result<String, String> {
    let invalid = "Enter a USD amount from 1.00 to 10000.00 with up to two decimal places.";
    let (whole, cents) = match input.split_once('.') {
        Some((whole, part)) if !part.is_empty() && part.len() <= 2 => (whole, part),
        Some(_) => return Err(invalid.into()),
        None => (input, ""),
    };
    if whole.is_empty()
        || !whole
            .bytes()
            .chain(cents.bytes())
            .all(|c| c.is_ascii_digit())
    {
        return Err(invalid.into());
    }
    let whole: u32 = whole.parse().map_err(|_| invalid)?;
    let normalized = format!("{whole}.{cents:0<2}");
    if !(1..=10000).contains(&whole) || (whole == 10000 && normalized != "10000.00") {
        return Err(invalid.into());
    }
    Ok(normalized)
}

fn parse_reference(s: &str) -> Result<String, String> {
    if s.strip_prefix("cs_").is_some_and(|id| {
        !id.is_empty()
            && id.len() <= 200
            && id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
    }) {
        Ok(s.into())
    } else {
        Err("Use the checkout reference printed when the order was created.".into())
    }
}

fn parse_request_id(s: &str) -> Result<String, String> {
    if s.split_once('-').is_some_and(|(sec, id)| {
        sec.len() == 10
            && sec.bytes().all(|c| c.is_ascii_digit())
            && id.len() == 32
            && id
                .bytes()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
    }) {
        Ok(s.into())
    } else {
        Err("Use the request ID printed before creating the checkout.".into())
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Status {
    Pending,
    Processing,
    Credited,
    Expired,
    Failed,
}

#[derive(Serialize, Deserialize)]
struct Order {
    reference: String,
    team_id: String,
    amount: String,
    currency: String,
    status: Status,
    #[serde(skip_serializing_if = "Option::is_none")]
    checkout_url: Option<String>,
}

impl Order {
    fn output(&self) -> Output {
        let state = match self.status {
            Status::Pending => "Awaiting payment",
            Status::Processing => "Awaiting credit",
            Status::Credited => "Credited",
            Status::Expired => "Expired",
            Status::Failed => "Payment failed",
        };
        let mut human = format!(
            "{state} · {} {}\nTeam: {}\nOrder: {}",
            self.amount, self.currency, self.team_id, self.reference
        );
        if let Some(url) = &self.checkout_url {
            human.push_str(&format!("\nPay here: {url}"));
        }
        Output::new(json!(self), human)
    }
    fn validate(&self, reference: &str) -> Result<()> {
        anyhow::ensure!(
            self.reference == reference,
            "Unexpected checkout reference in response."
        );
        Ok(())
    }
    fn finished(&self) -> Result<bool> {
        match self.status {
            Status::Pending | Status::Processing => Ok(false),
            Status::Credited => Ok(true),
            Status::Expired | Status::Failed => {
                Err(failure("top_up_unsuccessful", 4, &self.output().human))
            }
        }
    }
}

fn query(client: &Client, url: &str, token: &str, events: bool) -> Result<Response> {
    let accept = if events {
        "text/event-stream"
    } else {
        "application/json"
    };
    auth::checked(
        client
            .get(url)
            .bearer_auth(token)
            .header("Accept", accept)
            .send(),
        "Get top-up status",
    )
}

fn snapshot(response: Response, reference: &str) -> Result<Order> {
    let order: Order = response
        .json()
        .context("Invalid checkout status response")?;
    order.validate(reference)?;
    Ok(order)
}

fn read_events(response: Response, reference: &str) -> Result<Option<Order>> {
    for line in BufReader::new(response).lines() {
        let line =
            line.map_err(|_| failure("connection_failed", 5, "Top-up event stream interrupted."))?;
        if let Some(data) = line.strip_prefix("data:") {
            let order: Order =
                serde_json::from_str(data.trim()).context("Invalid checkout event")?;
            order.validate(reference)?;
            if order.finished()? {
                return Ok(Some(order));
            }
        }
    }
    Ok(None)
}

fn wait_for(
    client: &Client,
    url: &str,
    reference: &str,
    mut access: impl FnMut() -> Result<String>,
    timeout: Duration,
    interval: Duration,
) -> Result<Order> {
    let deadline = Instant::now() + timeout;
    let mut events = true;
    while Instant::now() < deadline {
        let token = access()?;
        let result = query(client, url, &token, events).and_then(|response| {
            if response
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .starts_with("text/event-stream")
            {
                return read_events(response, reference);
            }
            events = false;
            let order = snapshot(response, reference)?;
            Ok(order.finished()?.then_some(order))
        });
        match result {
            Ok(Some(order)) => return Ok(order),
            Ok(None) => (),
            Err(e)
                if e.downcast_ref::<Failure>()
                    .is_some_and(|f| f.1 == 5 || (events && f.3 == Some(406))) =>
            {
                events = false
            }
            Err(e) => return Err(e),
        }
        std::thread::sleep(interval.min(deadline.saturating_duration_since(Instant::now())));
    }
    Err(failure(
        "top_up_wait_timeout",
        5,
        &format!(
            "Timed out waiting for this order. Resume with 'fa billing top-up status {reference} --wait'."
        ),
    ))
}

pub(crate) fn execute(args: Args, json_mode: bool) -> Result<Output> {
    let client = auth::http()?;
    let required = if args.action.is_some() {
        auth::READ
    } else {
        auth::USE
    };
    execute_with(args, json_mode, &client, auth::ISSUER, || {
        auth::access(&client, required, Some(auth::LEGACY_TOP_UP))
    })
}

fn execute_with(
    args: Args,
    json_mode: bool,
    client: &Client,
    issuer: &str,
    access: impl Fn() -> Result<String>,
) -> Result<Output> {
    let base = format!("{issuer}/oauth/cli/top-ups");
    let reference = if let Some(Action::Status { reference, wait }) = args.action {
        if !wait {
            return Ok(snapshot(
                query(client, &format!("{base}/{reference}"), &access()?, false)?,
                &reference,
            )?
            .output());
        }
        reference
    } else {
        let amount = args.amount.context("Specify --amount in USD.")?;
        let request_id = args.request_id.unwrap_or_else(|| {
            format!(
                "{}-{:032x}",
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs(),
                rand::random::<u128>()
            )
        });
        let retry = format!("fa billing top-up --amount {amount} --request-id {request_id}");
        if !json_mode {
            eprintln!("Checkout request: {request_id}");
        }
        let loading = crate::terminal::loading("Creating payment link", json_mode);
        let token = access()?;
        let response = auth::checked(
            client
                .post(&base)
                .bearer_auth(token)
                .json(&json!({"amount":amount, "request_id":request_id}))
                .send(),
            "Create top-up",
        );
        let order: Order = match response.and_then(|r| {
            r.json().map_err(|_| {
                failure(
                    "checkout_response_unreadable",
                    5,
                    "Cannot read the checkout response.",
                )
            })
        }) {
            Ok(order) => order,
            Err(e) if e.downcast_ref::<Failure>().is_some_and(|f| f.1 == 5) => {
                return Err(failure(
                    "checkout_unconfirmed",
                    5,
                    &format!(
                        "Checkout creation could not be confirmed. Recover the same request within 23 hours: {retry}"
                    ),
                ));
            }
            Err(e) => return Err(e),
        };
        parse_reference(&order.reference).map_err(anyhow::Error::msg)?;
        anyhow::ensure!(
            order
                .checkout_url
                .as_ref()
                .is_some_and(|u| u.starts_with("https://")),
            "Checkout URL missing."
        );
        drop(loading);
        if args.no_wait {
            return Ok(order.output());
        }
        let receipt = order.output();
        if json_mode {
            eprintln!("{}", receipt.data);
        } else {
            println!("{}", receipt.human);
            std::io::stdout().flush()?;
        }
        order.reference
    };
    if !json_mode {
        eprintln!("Resume at any time: fa billing top-up status {reference} --wait");
    }
    Ok(wait_for(
        client,
        &format!("{base}/{reference}"),
        &reference,
        access,
        Duration::from_secs(600),
        Duration::from_secs(4),
    )?
    .output())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tiny_http::{Header, Response as Reply, Server};

    #[test]
    fn interactive_checkout_waits_for_the_created_order() {
        let server = Server::http("127.0.0.1:0").unwrap();
        let issuer = format!("http://{}", server.server_addr());
        let client = Client::builder().no_proxy().build().unwrap();
        let worker = std::thread::spawn(move || {
            let receive = || {
                server
                    .recv_timeout(Duration::from_secs(3))
                    .unwrap()
                    .unwrap()
            };
            let create = receive();
            assert_eq!(create.url(), "/oauth/cli/top-ups");
            let mut order = json!({
                "reference":"cs_test","team_id":"example","amount":"1.00","currency":"USD",
                "status":"pending","checkout_url":"https://example.invalid/pay"
            });
            std::thread::sleep(Duration::from_millis(350));
            create
                .respond(Reply::from_string(order.to_string()))
                .unwrap();
            let subscription = receive();
            assert_eq!(subscription.url(), "/oauth/cli/top-ups/cs_test");
            order["status"] = json!("credited");
            subscription
                .respond(
                    Reply::from_string(format!("data: {order}\n\n")).with_header(
                        Header::from_bytes("Content-Type", "text/event-stream").unwrap(),
                    ),
                )
                .unwrap();
        });
        let args = Args {
            amount: Some("1.00".to_owned()),
            request_id: None,
            no_wait: false,
            action: None,
        };
        let receipt =
            execute_with(args, false, &client, &issuer, || Ok("fixture".to_owned())).unwrap();
        worker.join().unwrap();
        assert_eq!(receipt.data["status"], "credited");
    }

    #[test]
    fn create_and_resume_an_order_after_stream_interruption() {
        let server = Server::http("127.0.0.1:0").unwrap();
        let issuer = format!("http://{}", server.server_addr());
        let client = Client::builder().no_proxy().build().unwrap();
        let worker = std::thread::spawn(move || {
            let order = |state| json!({"reference":"cs_fixture","amount":"1.50","currency":"USD","team_id":"example","status":state});
            for step in 0..4 {
                let mut request = server
                    .recv_timeout(Duration::from_secs(3))
                    .unwrap()
                    .unwrap();
                assert!(
                    request
                        .headers()
                        .iter()
                        .any(|h| h.field.equiv("Authorization")
                            && h.value.as_str() == "Bearer fixture-token")
                );
                let (content, mime) =
                    match step {
                        0 => {
                            assert_eq!(
                                (request.method().as_str(), request.url()),
                                ("POST", "/oauth/cli/top-ups")
                            );
                            let body: serde_json::Value =
                                serde_json::from_reader(request.as_reader()).unwrap();
                            assert_eq!(body["amount"], "1.50");
                            assert!(parse_request_id(body["request_id"].as_str().unwrap()).is_ok());
                            let mut created = order("pending");
                            created["checkout_url"] = json!("https://checkout.example/order");
                            (created.to_string(), "application/json")
                        }
                        1 => {
                            assert!(request.headers().iter().any(|h| h.field.equiv("Accept")
                                && h.value.as_str() == "text/event-stream"));
                            (
                                format!("data: {}\n\n", order("processing")),
                                "text/event-stream",
                            )
                        }
                        2 => {
                            request.respond(Reply::empty(503)).unwrap();
                            continue;
                        }
                        _ => {
                            assert_eq!(request.url(), "/oauth/cli/top-ups/cs_fixture");
                            assert!(request.headers().iter().any(|h| h.field.equiv("Accept")
                                && h.value.as_str() == "application/json"));
                            (order("credited").to_string(), "application/json")
                        }
                    };
                request
                    .respond(
                        Reply::from_string(content)
                            .with_header(Header::from_bytes("Content-Type", mime).unwrap()),
                    )
                    .unwrap();
            }
        });
        let access = || Ok("fixture-token".to_string());
        let args = Args {
            amount: Some(parse_amount("1.5").unwrap()),
            no_wait: true,
            request_id: None,
            action: None,
        };
        let receipt = execute_with(args, true, &client, &issuer, access).unwrap();
        assert_eq!(receipt.data["status"], "pending");
        let order = wait_for(
            &client,
            &format!("{issuer}/oauth/cli/top-ups/cs_fixture"),
            "cs_fixture",
            access,
            Duration::from_secs(2),
            Duration::ZERO,
        )
        .unwrap();
        assert!(order.finished().unwrap());
        worker.join().unwrap();
    }
}
