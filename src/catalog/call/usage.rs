use super::*;
use crate::terminal::one_line;

#[derive(Args)]
#[command(after_help = "Examples:
  fa billing usage --group-by product
  fa billing usage --product tts,asr --include-empty-days false --json

Requires team billing access (owner, admin or billing) and billing:read on scoped keys.
Dates are inclusive, up to 90 days per request, with a 730-day lookback.
Costs are in USD before applying credits. Today's numbers are partial and past days can change.
Use --json for exact amounts, funding details and days[].last_changed_at.")]
pub(crate) struct Usage {
    /// First UTC day (YYYY-MM-DD). Defaults to 29 days before --to
    #[arg(long, value_parser = date)]
    from: Option<Day>,
    /// Last UTC day (YYYY-MM-DD). Defaults to today
    #[arg(long, value_parser = date)]
    to: Option<Day>,
    /// Break down each day by sku (default) or product
    #[arg(long, value_parser = ["sku", "product"])]
    group_by: Option<String>,
    /// Product slugs, e.g. tts,asr. Repeat or separate with commas
    #[arg(long, value_delimiter = ',', value_parser = clap::builder::NonEmptyStringValueParser::new())]
    product: Vec<String>,
    /// Canonical model names, e.g. s3-pro. Repeat or separate with commas
    #[arg(long, value_delimiter = ',', value_parser = clap::builder::NonEmptyStringValueParser::new())]
    model: Vec<String>,
    /// Include days with no usage (default true)
    #[arg(long, action = clap::ArgAction::Set)]
    include_empty_days: Option<bool>,
    /// Require the key to belong to this team. Does not switch teams
    #[arg(long, value_parser = clap::builder::NonEmptyStringValueParser::new())]
    team_id: Option<String>,
    /// Use FISH_API_KEY instead of the signed-in device key
    #[arg(long)]
    use_api_key: bool,
}

#[derive(Clone)]
struct Day {
    text: String,
    ordinal: u32,
}

fn date(text: &str) -> std::result::Result<Day, &'static str> {
    const INVALID: &str = "Use a valid UTC date in YYYY-MM-DD format.";
    if text.len() != 10
        || !text.bytes().enumerate().all(|(i, b)| {
            if matches!(i, 4 | 7) {
                b == b'-'
            } else {
                b.is_ascii_digit()
            }
        })
    {
        return Err(INVALID);
    }
    let year: u32 = text[..4].parse().unwrap();
    let month: usize = text[5..7].parse().unwrap();
    let day: u32 = text[8..].parse().unwrap();
    let leap = year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400));
    let lengths = [
        31,
        if leap { 29 } else { 28 },
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    if year == 0 || !(1..=12).contains(&month) || !(1..=lengths[month - 1]).contains(&day) {
        return Err(INVALID);
    }
    let y = year - 1;
    let ordinal =
        365 * y + y / 4 - y / 100 + y / 400 + lengths[..month - 1].iter().sum::<u32>() + day;
    Ok(Day {
        text: text.to_owned(),
        ordinal,
    })
}

impl Usage {
    pub(super) fn into_call(self) -> Result<Call> {
        if let (Some(from), Some(to)) = (&self.from, &self.to)
            && !(from.ordinal..from.ordinal + 90).contains(&to.ordinal)
        {
            return Err(invalid(
                "Use --from on or before --to, at most 90 days inclusive.",
            ));
        }
        let mut call = Call::named("GET", "/v1/billing/usage", self.use_api_key);
        for (name, value) in [
            ("from", self.from.map(|d| d.text)),
            ("to", self.to.map(|d| d.text)),
            ("group_by", self.group_by),
            (
                "product",
                (!self.product.is_empty()).then(|| self.product.join(",")),
            ),
            (
                "model",
                (!self.model.is_empty()).then(|| self.model.join(",")),
            ),
            (
                "include_empty_days",
                self.include_empty_days.map(|b| b.to_string()),
            ),
            ("team_id", self.team_id),
        ] {
            if let Some(value) = value {
                call.query.push(format!("{name}={value}"));
            }
        }
        Ok(call)
    }

    pub(crate) fn execute(self) -> Result<Output> {
        let mut out = self.into_call()?.dispatch()?;
        out.human = render(&out.data)?;
        Ok(out)
    }
}

fn field(row: &Value, name: &str) -> String {
    row[name].as_str().map(one_line).unwrap_or_default()
}

fn usd(row: &Value, name: &str) -> String {
    row[name]
        .as_str()
        .map(|s| format!("{} USD", one_line(s)))
        .unwrap_or_else(|| "unavailable".into())
}

pub(super) fn render(data: &Value) -> Result<String> {
    let summary = &data["summary"];
    anyhow::ensure!(
        summary.is_object() && summary.get("cost_usd").is_some(),
        "Missing billing usage summary"
    );
    let mut lines = vec![
        format!(
            "Team {}  {} to {} UTC",
            field(data, "team_id"),
            field(data, "from"),
            field(data, "to")
        ),
        format!("Metered cost before credits: {}", usd(summary, "cost_usd")),
        format!(
            "Covered by credits: {}  Paid from balance: {}  Overage: {}",
            usd(summary, "covered_by_credits_usd"),
            usd(summary, "paid_from_balance_usd"),
            usd(summary, "overage_usd")
        ),
    ];
    for day in data["days"].as_array().into_iter().flatten() {
        let date = field(day, "date");
        if day["available"] == false {
            lines.push(format!("{date}  unavailable"));
            continue;
        }
        let note = if day["is_partial"] == true {
            " (partial)"
        } else {
            ""
        };
        lines.push(format!("{date}  {}{note}", usd(day, "cost_usd")));
        for item in day["items"].as_array().into_iter().flatten() {
            let label = if item["sku"].is_string() {
                field(item, "sku")
            } else {
                field(item, "product")
            };
            let quantity = field(item, "quantity");
            let units = if quantity.is_empty() {
                String::new()
            } else {
                format!("{quantity} {}  ", field(item, "unit"))
            };
            lines.push(format!("  {label}  {units}{}", usd(item, "cost_usd")));
        }
    }
    Ok(lines.join("\n"))
}
