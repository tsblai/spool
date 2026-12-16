use anyhow::{Result, bail, ensure};
use reqwest::Url;
use serde_json::Value;
use std::time::Duration;
use yoto_domain::{AudioFormat, Rules};

#[derive(Clone)]
pub(super) struct Station {
    pub title: String,
    pub url: String,
    pub format: AudioFormat,
    pub detail: String,
}

fn parse(rows: Vec<Value>) -> Vec<Station> {
    let mut seen = std::collections::HashSet::new();
    rows.into_iter()
        .filter_map(|row| {
            if row["lastcheckok"] != 1 || row["hls"] != 0 {
                return None;
            }
            let format = match row["codec"].as_str()?.to_ascii_uppercase().as_str() {
                "MP3" => AudioFormat::Mp3,
                "AAC" | "AAC+" => AudioFormat::Aac,
                _ => return None,
            };
            let raw = row["url_resolved"]
                .as_str()
                .filter(|s| !s.is_empty())
                .or_else(|| row["url"].as_str())?;
            let url = Url::parse(raw).ok()?;
            let host = url.domain()?.trim_end_matches('.');
            if url.scheme() != "https"
                || !host.contains('.')
                || host.ends_with(".local")
                || host.ends_with(".localhost")
                || !url.username().is_empty()
                || url.password().is_some()
                || [".pls", ".m3u", ".m3u8", ".asx"]
                    .iter()
                    .any(|ext| url.path().to_ascii_lowercase().ends_with(ext))
            {
                return None;
            }
            let title: String = row["name"]
                .as_str()?
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .take(Rules::TITLE_MAX)
                .collect();
            if title.is_empty() || !seen.insert(url.clone()) {
                return None;
            }
            let mut detail = vec![host.to_owned(), format.wire().to_uppercase()];
            if let Some(rate) = row["bitrate"].as_u64().filter(|v| *v > 0) {
                detail.push(format!("{rate} kbps"));
            }
            if let Some(country) = row["countrycode"].as_str().filter(|s| !s.is_empty()) {
                detail.push(country.to_owned());
            }
            Some(Station {
                title,
                url: url.into(),
                format,
                detail: detail.join(" · "),
            })
        })
        .take(30)
        .collect()
}

pub(super) async fn search(name: String) -> Result<Vec<Station>> {
    let client = reqwest::Client::builder()
        .user_agent("Spool/1.0 (https://github.com/tsblai/spool)")
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(12))
        .build()?;
    for host in ["de1", "de2", "all"] {
        let mut url = Url::parse(&format!(
            "https://{host}.api.radio-browser.info/json/stations/search"
        ))?;
        url.query_pairs_mut().extend_pairs([
            ("name", name.as_str()),
            ("hidebroken", "true"),
            ("limit", "150"),
            ("order", "clickcount"),
            ("reverse", "true"),
        ]);
        let result: Result<Vec<Value>> = async {
            let mut response = client.get(url).send().await?.error_for_status()?;
            let mut bytes = Vec::new();
            while let Some(chunk) = response.chunk().await? {
                ensure!(
                    bytes.len() + chunk.len() <= 2 << 20,
                    "Station list too large"
                );
                bytes.extend_from_slice(&chunk);
            }
            Ok(serde_json::from_slice(&bytes)?)
        }
        .await;
        if let Ok(rows) = result {
            return Ok(parse(rows));
        }
    }
    bail!("Radio Browser is unavailable. Please try again.")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn direct_streams_only() {
        let row = serde_json::json!({"name":" SomaFM   Groove Salad ","codec":"MP3","url_resolved":"https://ice6.somafm.com/groovesalad-128-mp3","bitrate":128,"countrycode":"US","lastcheckok":1,"hls":0});
        let mut rows = vec![row.clone(), row.clone()];
        for (key, value) in [
            ("codec", serde_json::json!("UNKNOWN")),
            ("hls", serde_json::json!(1)),
            ("lastcheckok", serde_json::json!(0)),
        ] {
            let mut bad = row.clone();
            bad["url_resolved"] = serde_json::json!("https://example.org/bad");
            bad[key] = value;
            rows.push(bad);
        }
        for url in [
            "http://example.org/a",
            "https://example.org/list.m3u8",
            "https://127.0.0.1/private",
            "https://user:pass@example.org/live",
        ] {
            let mut bad = row.clone();
            bad["url_resolved"] = serde_json::json!(url);
            rows.push(bad);
        }
        let stations = parse(rows);
        assert_eq!(stations.len(), 1);
        assert_eq!(stations[0].title, "SomaFM Groove Salad");
    }
    #[tokio::test]
    #[ignore = "live Radio Browser search"]
    async fn live_directory() -> Result<()> {
        let stations = search("SomaFM".into()).await?;
        assert!(!stations.is_empty());
        Ok(())
    }
}
