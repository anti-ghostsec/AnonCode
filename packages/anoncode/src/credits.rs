//! What is left to spend at a model provider, asked with the key the person gave for it.
//! The request goes to that provider only and carries nothing but the key.

use std::time::Duration;

use serde_json::Value;

#[derive(Clone, Debug, PartialEq)]
pub struct Credits {
    /// "$12.34", "¥110.00", "3.50 DIEM".
    pub left: String,
    /// Under a dollar or so, or the provider says it won't serve more.
    pub low: bool,
}

/// The providers that tell an ordinary key what is left.
pub fn known(provider: &str) -> bool {
    !pages(provider).is_empty()
}

/// Where each provider tells it, tried in order.
fn pages(provider: &str) -> &'static [&'static str] {
    match provider {
        // Its billing page wants an admin key; this one tells any key.
        "venice" => &["https://api.venice.ai/api/v1/api_keys/rate_limits"],
        "deepseek" => &["https://api.deepseek.com/user/balance"],
        // The account's credits are for management keys; other keys only learn what is left of their own limit.
        "openrouter" => &["https://openrouter.ai/api/v1/credits", "https://openrouter.ai/api/v1/key"],
        _ => &[],
    }
}

/// Asks the provider. `None`: it doesn't say, or didn't answer.
pub fn fetch(provider: &str, key: &str) -> Option<Credits> {
    // No redirects: the key goes to the provider's own address and nowhere else.
    let agent = ureq::AgentBuilder::new().redirects(0).https_only(true).user_agent("Mozilla/5.0").timeout(Duration::from_secs(15)).build();
    pages(provider).iter().find_map(|page| {
        let answer = agent.get(page).set("authorization", &format!("Bearer {key}")).call().ok()?.into_string().ok()?;
        read(provider, &serde_json::from_str(&answer).ok()?)
    })
}

/// An amount given as a number or as text.
fn amount(v: &Value) -> Option<f64> {
    v.as_f64().or_else(|| v.as_str()?.parse().ok())
}

pub fn dollars(v: f64) -> String {
    let sign = if v < 0.0 { "-" } else { "" };
    let v = v.abs();
    if v > 0.0 && v < 0.01 { format!("{sign}<$0.01") } else { format!("{sign}${v:.2}") }
}

fn read(provider: &str, answer: &Value) -> Option<Credits> {
    let data = answer.get("data").unwrap_or(answer);
    match provider {
        "venice" => {
            let of = |k: &str| amount(&data["balances"][k]).unwrap_or(0.0);
            data["balances"].as_object()?;
            let (usd, diem) = (of("USD") + of("BUNDLED_CREDITS"), of("DIEM"));
            let left = if diem > 0.0 && usd > 0.0 { format!("{} + {diem:.2} DIEM", dollars(usd)) } else if diem > 0.0 { format!("{diem:.2} DIEM") } else { dollars(usd) };
            Some(Credits { left, low: usd + diem < 1.0 || data["accessPermitted"] == false })
        }
        "deepseek" => {
            let all = data["balance_infos"].as_array()?;
            let info = all.iter().find(|i| amount(&i["total_balance"]).is_some_and(|a| a > 0.0)).or(all.first())?;
            let total = amount(&info["total_balance"])?;
            let yuan = info["currency"] == "CNY";
            Some(Credits { left: if yuan { format!("¥{total:.2}") } else { dollars(total) }, low: total < if yuan { 7.0 } else { 1.0 } || data["is_available"] == false })
        }
        "openrouter" => {
            let left = match (amount(&data["total_credits"]), amount(&data["total_usage"])) {
                (Some(bought), Some(used)) => bought - used,
                _ => amount(&data["limit_remaining"])?,
            };
            Some(Credits { left: dollars(left), low: left < 1.0 })
        }
        _ => None,
    }
}

/// What a chat has cost in US dollars, with the helper agents and reviewers it started.
pub fn spent(sessions: &[Value], chat: &str) -> f64 {
    let mut family = vec![chat];
    let mut next = 0;
    while next < family.len() {
        let parent = family[next];
        for s in sessions {
            if let (Some(id), true) = (s["id"].as_str(), s["parentID"] == parent) {
                if !family.contains(&id) {
                    family.push(id);
                }
            }
        }
        next += 1;
    }
    sessions.iter().filter(|s| s["id"].as_str().is_some_and(|id| family.contains(&id))).filter_map(|s| s["cost"].as_f64()).sum()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn left(provider: &str, answer: Value) -> Option<(String, bool)> {
        read(provider, &answer).map(|c| (c.left, c.low))
    }

    #[test]
    fn each_providers_answer_is_read() {
        let venice = |usd: f64, diem: f64| json!({ "data": { "accessPermitted": true, "balances": { "USD": usd, "DIEM": diem, "BUNDLED_CREDITS": 0 } } });
        assert_eq!(left("venice", venice(21.388, 0.0)), Some(("$21.39".into(), false)));
        assert_eq!(left("venice", venice(0.4, 0.0)), Some(("$0.40".into(), true)));
        assert_eq!(left("venice", venice(0.0, 3.5)), Some(("3.50 DIEM".into(), false)));
        assert_eq!(left("venice", json!({ "error": "no" })), None);
        assert_eq!(left("deepseek", json!({ "is_available": true, "balance_infos": [{ "currency": "CNY", "total_balance": "110.00" }] })), Some(("¥110.00".into(), false)));
        assert_eq!(left("openrouter", json!({ "data": { "total_credits": 10, "total_usage": 9.5 } })), Some(("$0.50".into(), true)));
        assert_eq!(left("openrouter", json!({ "data": { "limit": 20, "limit_remaining": 12.0 } })), Some(("$12.00".into(), false)));
        // A key with no limit of its own says nothing about the account.
        assert_eq!(left("openrouter", json!({ "data": { "limit_remaining": null, "usage": 3 } })), None);
    }

    #[test]
    fn a_chats_cost_takes_in_its_helpers() {
        let list = [json!({ "id": "a", "cost": 0.25 }), json!({ "id": "b", "parentID": "a", "cost": 0.5 }), json!({ "id": "c", "parentID": "b", "cost": 1.0 }), json!({ "id": "d", "cost": 8.0 })];
        assert_eq!(spent(&list, "a"), 1.75);
        assert_eq!(spent(&list, ""), 0.0);
        assert_eq!(dollars(0.004), "<$0.01");
    }
}
