//! Opt-in PlayStation trophy metadata preview.

use std::collections::{BTreeSet, HashMap};
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use hydra_core::achievements::Achievement;
use serde_json::{Value, json};

#[derive(Clone, Copy)]
struct TrophyMetadata {
    percentage: Option<f64>,
}

type TrophySet = HashMap<u64, TrophyMetadata>;

static CACHE: LazyLock<Mutex<HashMap<String, Option<TrophySet>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

static LOAD_GATE: Mutex<()> = Mutex::new(());

fn enabled() -> bool {
    std::env::var("HYDRA_DEV_RARITY_PREVIEW").as_deref() == Ok("1")
}

fn valid_percentage(value: f64) -> bool {
    value.is_finite() && (0.0..=100.0).contains(&value)
}

fn trophy_key(achievement: &Achievement) -> Option<(String, u64)> {
    let definitions = [json!({
        "icon": &achievement.icon,
        "icongray": &achievement.icon_gray,
    })];

    let ids = crate::rpcs3_trophies::np_comm_ids_from_icons(&definitions);

    let [set] = ids.as_slice() else {
        return None;
    };

    let name_id = achievement.name.parse::<u64>().ok();

    let icon_id = [&achievement.icon, &achievement.icon_gray]
        .into_iter()
        .find_map(|icon| {
            icon.split('?')
                .next()?
                .rsplit('/')
                .next()?
                .split('.')
                .next()?
                .parse::<u64>()
                .ok()
        });

    let id = match (name_id, icon_id) {
        (Some(name), Some(icon)) if name != icon => return None,
        (Some(name), _) => name,
        (_, Some(icon)) => icon,
        _ => return None,
    };

    Some((set.clone(), id))
}

pub fn is_playstation_trophy(achievement: &Achievement) -> bool {
    trophy_key(achievement).is_some()
}

fn fetch_set(npwr: &str) -> Option<TrophySet> {
    let http = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(8))
        .build()
        .ok()?;

    let search_url = reqwest::Url::parse_with_params(
        "https://api.psray.net/trophies",
        [("q", npwr), ("per_page", "24"), ("lang", "en")],
    )
    .ok()?;

    let search = http
        .get(search_url)
        .send()
        .ok()?
        .error_for_status()
        .ok()?
        .json::<Value>()
        .ok()?;

    let set = search["data"].as_array()?.iter().find(|s| {
        s["np_communication_id"]
            .as_str()
            .is_some_and(|id| id.eq_ignore_ascii_case(npwr))
            && s["platform"].as_array().is_some_and(|platforms| {
                platforms.iter().any(|p| {
                    matches!(p.as_str(), Some("PS3" | "PS4"))
                })
            })
    })?;

    let set_id = set["id"].as_u64()?;

    let response = http
        .get(format!(
            "https://api.psray.net/trophies/{set_id}?lang=en"
        ))
        .send()
        .ok()?
        .error_for_status()
        .ok()?
        .json::<Value>()
        .ok()?;

    let data = &response["data"];

    if !data["trophy_set"]["np_communication_id"]
        .as_str()
        .is_some_and(|id| id.eq_ignore_ascii_case(npwr))
    {
        return None;
    }

    let mut trophies = HashMap::new();

    for group in data["groups"].as_array()? {
        let Some(entries) = group["trophies"].as_array() else {
            continue;
        };

        for trophy in entries {
            let Some(id) = trophy["psn_trophy_id"].as_u64() else {
                continue;
            };

            if !trophy["np_communication_id"]
                .as_str()
                .is_some_and(|set| set.eq_ignore_ascii_case(npwr))
            {
                continue;
            }

            let percentage = trophy["psn_earned_rate"]
                .as_f64()
                .or_else(|| {
                    trophy["psn_earned_rate"]
                        .as_str()?
                        .parse::<f64>()
                        .ok()
                })
                .filter(|&p| valid_percentage(p));

            trophies.insert(id, TrophyMetadata { percentage });
        }
    }

    (!trophies.is_empty()).then_some(trophies)
}

fn ensure_cached(set: &str) {
    let Ok(_gate) = LOAD_GATE.lock() else {
        return;
    };

    if CACHE
        .lock()
        .map(|cache| cache.contains_key(set))
        .unwrap_or(true)
    {
        return;
    }

    let result = fetch_set(set);

    log::info!(
        target: "achievements",
        "PSN preview: {set}, {} trophies fetched",
        result.as_ref().map_or(0, |t| t.len())
    );

    if let Ok(mut cache) = CACHE.lock() {
        cache.insert(set.to_string(), result);
    }
}

fn metadata(achievement: &Achievement) -> Option<TrophyMetadata> {
    let (set, id) = trophy_key(achievement)?;

    CACHE.lock().ok()?
        .get(&set)?
        .as_ref()?
        .get(&id)
        .copied()
}

pub fn fill_cached_rarity(achievements: &mut [Achievement]) {
    if !enabled() {
        return;
    }

    for achievement in achievements {
        if achievement.global_unlock_percentage
            .is_some_and(valid_percentage)
        {
            continue;
        }

        if let Some(data) = metadata(achievement) {
            achievement.global_unlock_percentage = data.percentage;
        }
    }
}

pub fn fill_preview_rarity(achievements: &mut [Achievement]) {
    if !enabled() {
        return;
    }

    let sets: BTreeSet<String> = achievements
        .iter()
        .filter(|a| {
            !a.global_unlock_percentage.is_some_and(valid_percentage)
        })
        .filter_map(|a| trophy_key(a).map(|(set, _)| set))
        .collect();

    for set in sets {
        ensure_cached(&set);
    }

    fill_cached_rarity(achievements);
}
