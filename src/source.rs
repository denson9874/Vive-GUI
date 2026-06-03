use crate::models::{FeatureCatalog, FeatureEntry, FeatureGroup};
use anyhow::{Context, Result};
use chrono::Utc;
use regex::Regex;
use scraper::{ElementRef, Html, Selector};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

pub const PUREINFOTECH_URL: &str =
    "https://pureinfotech.com/vivetool-codes-enable-features-windows-11/";

#[derive(Debug, Clone)]
pub struct SourceFetcher {
    client: reqwest::blocking::Client,
}

impl SourceFetcher {
    pub fn new() -> Result<Self> {
        let client = reqwest::blocking::Client::builder()
            .user_agent("ViveIdManager/0.1")
            .build()
            .context("failed to build HTTP client")?;
        Ok(Self { client })
    }

    pub fn fetch_catalog(&self) -> Result<FeatureCatalog> {
        let response = self
            .client
            .get(PUREINFOTECH_URL)
            .send()
            .context("failed to fetch Pureinfotech ViveTool article")?
            .error_for_status()
            .context("Pureinfotech returned an error status")?;

        let http_last_modified = response
            .headers()
            .get(reqwest::header::LAST_MODIFIED)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        let body = response.text().context("failed to read article response")?;
        parse_catalog(&body, http_last_modified, PUREINFOTECH_URL)
    }
}

pub fn parse_catalog(
    html: &str,
    http_last_modified: Option<String>,
    source_url: &str,
) -> Result<FeatureCatalog> {
    let document = Html::parse_document(html);
    let title_selector = Selector::parse("h1").expect("valid h1 selector");
    let time_selector = Selector::parse("time, meta[property='article:modified_time']")
        .expect("valid time selector");
    let article_selector = Selector::parse("h1, h2, h3, h4, li").expect("valid article selector");

    let title = document
        .select(&title_selector)
        .next()
        .map(|node| element_text(&node))
        .filter(|text| !text.is_empty())
        .unwrap_or_else(|| {
            "Complete list of ViveTool codes to enable hidden features on Windows 11".to_owned()
        });

    let source_updated_at = document.select(&time_selector).find_map(|node| {
        node.value()
            .attr("datetime")
            .or_else(|| node.value().attr("content"))
            .map(str::to_owned)
            .or_else(|| {
                let text = element_text(&node);
                (!text.is_empty()).then_some(text)
            })
    });

    let mut hasher = Sha256::new();
    hasher.update(html.as_bytes());
    let content_hash = format!("{:x}", hasher.finalize());

    let fetched_at = Utc::now();
    let mut in_code_section = false;
    let mut section_path: Vec<String> = Vec::new();
    let mut groups: BTreeMap<Vec<String>, Vec<FeatureEntry>> = BTreeMap::new();

    for node in document.select(&article_selector) {
        let tag = node.value().name();
        let text = normalize_ws(&element_text(&node));
        if text.is_empty() {
            continue;
        }

        match tag {
            "h2" => {
                if text.contains("ViveTool codes to enable features") {
                    in_code_section = true;
                    section_path.clear();
                    section_path.push(text);
                } else if in_code_section {
                    break;
                }
            }
            "h3" if in_code_section => {
                section_path.truncate(1);
                section_path.push(text);
            }
            "h4" if in_code_section => {
                section_path.truncate(2);
                section_path.push(text.trim_end_matches(':').to_owned());
            }
            "li" if in_code_section => {
                let code_values = direct_code_values(&node);
                let ids = code_values
                    .iter()
                    .flat_map(|value| parse_feature_ids(value))
                    .collect::<Vec<_>>();
                if ids.is_empty() {
                    continue;
                }

                let description = clean_description(&text, &code_values);
                let group_path = if section_path.is_empty() {
                    vec!["ViveTool codes".to_owned()]
                } else {
                    section_path.clone()
                };

                groups
                    .entry(group_path.clone())
                    .or_default()
                    .push(FeatureEntry {
                        ids,
                        description,
                        group_path,
                        source_url: source_url.to_owned(),
                        first_seen_at: fetched_at,
                    });
            }
            _ => {}
        }
    }

    Ok(FeatureCatalog {
        title,
        source_url: source_url.to_owned(),
        source_updated_at,
        http_last_modified,
        fetched_at,
        content_hash,
        groups: groups
            .into_iter()
            .map(|(path, entries)| FeatureGroup { path, entries })
            .collect(),
    })
}

pub fn parse_feature_ids(value: &str) -> Vec<u64> {
    let token_re = Regex::new(r"\d+").expect("valid id regex");
    value
        .split(',')
        .flat_map(|part| {
            let digits = token_re
                .find_iter(part)
                .map(|m| m.as_str())
                .collect::<String>();
            if digits.len() > 10 && digits.len() % 8 == 0 {
                digits
                    .as_bytes()
                    .chunks(8)
                    .filter_map(|chunk| std::str::from_utf8(chunk).ok())
                    .filter_map(|chunk| chunk.parse::<u64>().ok())
                    .collect::<Vec<_>>()
            } else if (7..=10).contains(&digits.len()) {
                digits.parse::<u64>().ok().into_iter().collect::<Vec<_>>()
            } else {
                Vec::new()
            }
        })
        .collect()
}

fn clean_description(text: &str, code_values: &[String]) -> String {
    let mut description = text.to_owned();
    for code in code_values {
        description = description.replace(code, "");
    }
    normalize_ws(
        description
            .trim()
            .trim_start_matches([':', '-', ' ', '\u{a0}'])
            .trim_end_matches(',')
            .trim(),
    )
}

fn direct_code_values(node: &ElementRef<'_>) -> Vec<String> {
    node.children()
        .filter_map(ElementRef::wrap)
        .filter(|child| child.value().name() == "code")
        .map(|child| element_text(&child))
        .collect()
}

fn element_text(node: &ElementRef<'_>) -> String {
    normalize_ws(&node.text().collect::<Vec<_>>().join(" "))
}

fn normalize_ws(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_comma_ids_and_malformed_colon() {
        assert_eq!(
            parse_feature_ids("58381341,58527096,57156807,57259990:"),
            vec![58381341, 58527096, 57156807, 57259990]
        );
    }

    #[test]
    fn splits_concatenated_eight_digit_ids() {
        assert_eq!(
            parse_feature_ids("5898917758989002"),
            vec![58989177, 58989002]
        );
    }

    #[test]
    fn parses_article_fixture_groups_and_entries() {
        let html = include_str!("../tests/fixtures/pureinfotech_sample.html");
        let catalog = parse_catalog(
            html,
            Some("Wed, 03 Jun 2026 00:52:31 GMT".to_owned()),
            PUREINFOTECH_URL,
        )
        .expect("fixture parses");

        assert_eq!(
            catalog.source_updated_at.as_deref(),
            Some("2026-06-01T13:12:17-04:00")
        );
        assert_eq!(catalog.groups.len(), 2);
        assert_eq!(catalog.total_entries(), 4);
        assert!(catalog.all_ids().contains(&58989092));
        assert!(catalog.all_ids().contains(&57259990));
        assert!(catalog.all_ids().contains(&58989177));
        assert!(catalog.all_ids().contains(&58989002));
    }

    #[test]
    #[ignore = "live network check for the current Pureinfotech article"]
    fn live_fetch_current_article_has_feature_ids() {
        let catalog = SourceFetcher::new()
            .and_then(|fetcher| fetcher.fetch_catalog())
            .expect("live article fetch parses");

        assert!(catalog.total_entries() > 10);
        assert!(catalog.all_ids().len() > 10);
        assert!(catalog.http_last_modified.is_some());
    }
}
