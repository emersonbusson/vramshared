// Author: Emerson Busson
// Email: emersonbusson@gmail.com
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-cli/src/monitor/dashboard/compression.rs
//! Width-aware zram compression summary.

use super::super::i18n::{DashboardPhrase, dashboard_phrase};
use super::{Language, Observation, fmt_bytes, text};
use crate::zram_compression::{compression_ratio_of, resident_compression_from_status};
use ratatui::text::Line;

const ZRAM_PAGE_BYTES: u64 = 4096;

pub(super) fn compression_line(
    observation: &Observation,
    language: Language,
    width: usize,
) -> Option<String> {
    let zram = observation.value("zram_compression")?;
    let Some((original, stored)) = resident_compression_from_status(zram) else {
        let label = text(language).not_measured;
        return Some(if Line::from(label).width() <= width {
            label.to_string()
        } else {
            String::new()
        });
    };
    let cost = zram.get("mem_used_bytes").and_then(|value| value.as_u64());
    let pages = zram.get("huge_pages").and_then(|value| value.as_u64());
    let compressor = zram
        .get("compressor")
        .and_then(|value| value.as_str())
        .unwrap_or("n/a");
    let ratio = compression_ratio_of(original, stored);
    let text = text(language);
    let backed = zram
        .get("backed_data_bytes")
        .and_then(|value| value.as_u64())
        .unwrap_or(0);
    let same_bytes = zram
        .get("same_pages")
        .and_then(|value| value.as_u64())
        .unwrap_or(0)
        .saturating_mul(ZRAM_PAGE_BYTES);
    let ratio = ratio.map_or_else(
        || text.not_measured.to_string(),
        |ratio| format!("{}:1", language.number(format!("{ratio:.2}"))),
    );
    let saved = cost.map_or(0, |bytes| original.saturating_sub(bytes));
    let resident_orig = original.saturating_sub(backed).saturating_sub(same_bytes);
    let mut line = if resident_orig == 0 && stored == 0 {
        let zero_resident = match language {
            Language::En => format!(" {}: 0 B resident", text.zram),
            Language::PtBr => format!(" {}: 0 B residente", text.zram),
        };
        if backed > 0 {
            let spilled = match language {
                Language::En => format!(
                    " {}: 0 B in RAM ({} on origin)",
                    text.zram,
                    fmt_bytes(backed, language)
                ),
                Language::PtBr => format!(
                    " {}: 0 B em RAM ({} na origem)",
                    text.zram,
                    fmt_bytes(backed, language)
                ),
            };
            if Line::from(spilled.as_str()).width() <= width {
                spilled
            } else {
                zero_resident
            }
        } else {
            zero_resident
        }
    } else if stored == 0 {
        format!(" {}: {ratio}", text.zram)
    } else if saved > 0 {
        let with_saved = format!(
            " {} → {}  {ratio} ({} {})",
            fmt_bytes(original, language),
            fmt_bytes(stored, language),
            dashboard_phrase(language, DashboardPhrase::SavedLabel),
            fmt_bytes(saved, language),
        );
        if Line::from(with_saved.as_str()).width() <= width {
            with_saved
        } else {
            format!(
                " {} → {}  {ratio}",
                fmt_bytes(original, language),
                fmt_bytes(stored, language),
            )
        }
    } else {
        format!(
            " {} → {}  {ratio}",
            fmt_bytes(original, language),
            fmt_bytes(stored, language),
        )
    };
    if Line::from(line.as_str()).width() > width {
        line = if resident_orig == 0 && stored == 0 {
            format!(" {}: 0 B", text.zram)
        } else {
            format!(" {}: {ratio}", text.zram)
        };
    }
    let pages_item = match pages {
        Some(pages) => {
            let one_to_one_bytes = pages.saturating_mul(ZRAM_PAGE_BYTES);
            format!(
                "{pages} {} ({})",
                dashboard_phrase(language, DashboardPhrase::PagesOneToOne),
                fmt_bytes(one_to_one_bytes, language)
            )
        }
        None => text.not_measured.to_string(),
    };
    for item in [
        format!(
            "{} {}",
            text.cost,
            cost.map_or_else(
                || text.not_measured.to_string(),
                |bytes| fmt_bytes(bytes, language)
            )
        ),
        compressor.to_string(),
        pages_item,
    ] {
        let candidate = format!("{line}  · {item}");
        if Line::from(candidate.as_str()).width() > width {
            break;
        }
        line = candidate;
    }
    Some(if Line::from(line.as_str()).width() <= width {
        line
    } else {
        String::new()
    })
}
