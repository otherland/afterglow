use serde::{Deserialize, Serialize};
use std::{fmt::Write, path::Path};

const KEEP_SECONDS: u64 = 120 * 86400;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Sample {
    pub t: u64,
    pub used: f64,
    pub entitlement: f64,
    pub resets: String,
}

#[derive(Debug, PartialEq)]
pub struct Day {
    pub date: String,
    pub burn: Option<f64>,
    pub cumulative: Option<f64>,
}

pub fn load(path: &Path) -> Vec<Sample> {
    std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

pub fn record(path: &Path, sample: Sample) -> Result<(), String> {
    let mut samples = load(path);
    samples.retain(|s| s.t + KEEP_SECONDS > sample.t);
    samples.push(sample);
    let tmp = path.with_extension("json.tmp");
    let bytes = serde_json::to_vec(&samples).map_err(|e| e.to_string())?;
    std::fs::write(&tmp, bytes)
        .and_then(|_| std::fs::rename(&tmp, path))
        .map_err(|e| format!("Cannot save history: {e}"))
}

// Days since 1970-01-01 <-> (year, month, day), proleptic Gregorian.
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

fn parse_date(s: &str) -> Option<i64> {
    let mut parts = s.get(..10)?.split('-');
    let y = parts.next()?.parse().ok()?;
    let m: i64 = parts.next()?.parse().ok()?;
    let d: i64 = parts.next()?.parse().ok()?;
    ((1..=12).contains(&m) && (1..=31).contains(&d)).then(|| days_from_civil(y, m, d))
}

fn format_date(day: i64) -> String {
    let (y, m, d) = civil_from_days(day);
    format!("{y:04}-{m:02}-{d:02}")
}

/// One entry per day of the billing month ending at `resets`, from sampled usage.
/// A day's burn is its closing balance minus the previous observed closing balance;
/// the first observed day has no burn because the earlier balance is unknown.
pub fn month(samples: &[Sample], resets: &str) -> Vec<Day> {
    let Some(end) = parse_date(resets) else {
        return Vec::new();
    };
    let (y, m, d) = civil_from_days(end);
    let start = if m == 1 {
        days_from_civil(y - 1, 12, d.min(28))
    } else {
        days_from_civil(y, m - 1, d.min(28))
    };
    let mut closing: Vec<Option<f64>> = vec![None; (end - start).max(0) as usize];
    let mut ordered: Vec<&Sample> = samples.iter().filter(|s| s.resets == resets).collect();
    ordered.sort_by_key(|s| s.t);
    for s in ordered {
        let idx = (s.t / 86400) as i64 - start;
        if (0..closing.len() as i64).contains(&idx) {
            closing[idx as usize] = Some(s.used);
        }
    }
    let mut previous: Option<f64> = None;
    closing
        .iter()
        .enumerate()
        .map(|(i, used)| {
            let burn = used.and_then(|u| previous.map(|p| (u - p).max(0.0)));
            if used.is_some() {
                previous = *used;
            }
            Day {
                date: format_date(start + i as i64),
                burn,
                cumulative: *used,
            }
        })
        .collect()
}

pub fn date_of(unix_seconds: u64) -> String {
    format_date((unix_seconds / 86400) as i64)
}

fn thousands(value: f64) -> String {
    let digits = format!("{:.0}", value.abs());
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn weekday(date: &str) -> (&'static str, bool) {
    const NAMES: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
    let index = parse_date(date).map_or(0, |d| d.rem_euclid(7)) as usize;
    (NAMES[index], index == 2 || index == 3)
}

fn nice_ceiling(value: f64) -> f64 {
    let magnitude = 10f64.powf(value.max(1.0).log10().floor());
    [1.6, 2.0, 2.4, 3.2, 4.0, 4.8, 6.0, 8.0, 10.0]
        .iter()
        .map(|step| step * magnitude)
        .find(|candidate| *candidate >= value)
        .unwrap_or(magnitude * 10.0)
}

pub fn html(days: &[Day], entitlement: f64, today: &str, panel: &str) -> String {
    const W: f64 = 388.0;
    const H: f64 = 150.0;
    const LEFT: f64 = 34.0;
    let plot = W - LEFT;
    let burns: Vec<f64> = days.iter().filter_map(|d| d.burn).collect();
    let total = days.iter().rev().find_map(|d| d.cumulative).unwrap_or(0.0);
    let average = if burns.is_empty() {
        0.0
    } else {
        burns.iter().sum::<f64>() / burns.len() as f64
    };
    let peak = burns.iter().cloned().fold(0.0, f64::max);
    let ceiling = nice_ceiling(peak * 1.05);
    let remaining_days = days.iter().filter(|d| d.date.as_str() > today).count() as f64;
    let projected = total + average * remaining_days;
    let used_pct = if entitlement > 0.0 {
        (total / entitlement * 100.0).min(100.0)
    } else {
        0.0
    };
    let projected_pct = if entitlement > 0.0 {
        projected / entitlement * 100.0
    } else {
        0.0
    };
    let slot = plot / days.len().max(1) as f64;
    let y_of = |v: f64| H - v / ceiling * H;

    let mut grid = String::new();
    for step in 0..=4 {
        let v = ceiling * step as f64 / 4.0;
        let _ = write!(
            grid,
            r#"<line class="grid" x1="{LEFT}" x2="{W}" y1="{y:.1}" y2="{y:.1}"/><text class="ylab" x="{x}" y="{ty:.1}">{label}</text>"#,
            y = y_of(v),
            x = LEFT - 6.0,
            ty = y_of(v) + 3.5,
            label = thousands(v),
        );
    }

    let mut bars = String::new();
    let mut ticks = String::new();
    for (i, day) in days.iter().enumerate() {
        let x = LEFT + i as f64 * slot;
        let (name, weekend) = weekday(&day.date);
        let dom: u32 = day.date.get(8..).and_then(|d| d.parse().ok()).unwrap_or(0);
        let label = format!("{name} {dom}");
        let is_today = day.date == today;
        let future = day.date.as_str() > today;
        let today_index = days.iter().position(|d| d.date == today);
        let near_today = today_index.is_some_and(|t| i != t && i.abs_diff(t) < 3);
        if (i % 7 == 0 && !near_today) || is_today {
            let _ = write!(
                ticks,
                r#"<text class="xlab{}" x="{:.1}" y="{}" text-anchor="middle">{dom}</text>"#,
                if is_today { " now" } else { "" },
                x + slot / 2.0,
                H + 15.0
            );
        }
        let tip = match (day.burn, day.cumulative) {
            (Some(b), Some(c)) => format!(
                "<tspan class=\"tt\">{label}</tspan> · {} credits · {} total ({:.0}%)",
                thousands(b),
                thousands(c),
                if entitlement > 0.0 {
                    c / entitlement * 100.0
                } else {
                    0.0
                }
            ),
            (None, Some(c)) => format!(
                "<tspan class=\"tt\">{label}</tspan> · tracking began · {} total",
                thousands(c)
            ),
            _ if future => format!("<tspan class=\"tt\">{label}</tspan> · upcoming"),
            _ => format!("<tspan class=\"tt\">{label}</tspan> · no data"),
        };
        let bar = match day.burn {
            Some(b) => {
                let h = (b / ceiling * H).max(2.0);
                format!(
                    r#"<rect class="bar{}{}" style="animation-delay:{}ms" x="{:.1}" y="{:.1}" width="{:.1}" height="{h:.1}" rx="3"/>"#,
                    if weekend { " we" } else { "" },
                    if is_today { " today" } else { "" },
                    i * 18,
                    x + slot * 0.16,
                    H - h,
                    slot * 0.68,
                )
            }
            None => format!(
                r#"<circle class="dot" cx="{:.1}" cy="{H}" r="1.5"/>"#,
                x + slot / 2.0
            ),
        };
        let _ = write!(
            bars,
            r#"<g class="d"><rect class="hit" x="{x:.1}" y="-34" width="{slot:.1}" height="{}"/>{bar}<text class="tip" x="{LEFT}" y="-16">{tip}</text></g>"#,
            H + 34.0
        );
    }
    let average_line = if average > 0.0 {
        format!(
            r#"<line class="avg" x1="{LEFT}" x2="{W}" y1="{y:.1}" y2="{y:.1}"/><text class="avglab" x="{W}" y="{ty:.1}" text-anchor="end">avg {}</text>"#,
            thousands(average),
            y = y_of(average),
            ty = y_of(average) - 4.0,
        )
    } else {
        String::new()
    };
    format!(
        r##"<!doctype html><meta charset="utf-8"><style>
html,body{{margin:0;min-height:100%;background-attachment:fixed;background:radial-gradient(120% 90% at 0% 0%,#2a1f3d 0%,#16131f 55%);color:#eae6f5;font:12px -apple-system,"SF Pro Text",Segoe UI,sans-serif;overflow:hidden;-webkit-user-select:none;cursor:default}}
.w{{padding:16px 16px 12px}}
.top{{display:flex;justify-content:space-between;align-items:baseline}}
.big{{font-size:24px;font-weight:700;letter-spacing:-.5px}}.big small{{font-size:12px;font-weight:500;color:#9d96b5;letter-spacing:0}}
.pct{{font-size:12px;color:#ffb089;font-weight:600}}
.meter{{height:5px;border-radius:3px;background:#ffffff14;margin:8px 0 12px;position:relative;overflow:hidden}}
.meter i{{position:absolute;left:0;top:0;bottom:0;border-radius:3px;background:linear-gradient(90deg,#ff8a5c,#d9479b)}}
.meter b{{position:absolute;top:0;bottom:0;width:2px;background:#fff9}}
.chips{{display:flex;gap:8px;margin-bottom:14px}}
.chip{{flex:1;background:#ffffff0d;border:1px solid #ffffff12;border-radius:8px;padding:6px 8px}}
.chip span{{display:block;color:#9d96b5;font-size:10px;text-transform:uppercase;letter-spacing:.5px}}
.chip strong{{font-size:14px}}
svg{{overflow:visible;display:block;margin:34px 0 24px}}
.grid{{stroke:#ffffff12;stroke-width:1}}.ylab{{fill:#6f6987;font-size:9px;text-anchor:end}}
.xlab{{fill:#6f6987;font-size:10px}}.xlab.now{{fill:#ffb089;font-weight:700}}
.bar{{fill:url(#g);transform-box:fill-box;transform-origin:bottom;animation:grow .5s cubic-bezier(.2,.8,.2,1) backwards}}
.bar.we{{opacity:.55}}.bar.today{{fill:url(#t);filter:drop-shadow(0 0 6px #ff8a5c88)}}
@keyframes grow{{from{{transform:scaleY(0)}}}}
.dot{{fill:#ffffff22}}.avg{{stroke:#7be0c3;stroke-width:1;stroke-dasharray:4 3;opacity:.8}}.avglab{{fill:#7be0c3;font-size:9px}}
.hit{{fill:transparent}}.d:hover .hit{{fill:#ffffff0a}}.d:hover .bar{{filter:brightness(1.35)}}
.tip{{display:none;fill:#cfc9e4;font-size:11px}}.tt{{fill:#fff;font-weight:600}}.d:hover .tip{{display:block}}
.p{{margin-top:6px}}.p h2{{font-size:13px;margin:0 0 10px}}
.kv{{display:grid;grid-template-columns:1fr 1fr;gap:8px 12px}}
.kv span{{display:block;color:#9d96b5;font-size:10px;text-transform:uppercase;letter-spacing:.5px}}.kv b{{font-size:12px;font-weight:600;word-break:break-all}}
.err{{color:#ff9aa8;margin:10px 0 0;line-height:1.4}}
.btns{{display:flex;gap:8px;margin-top:14px}}
.btns button{{flex:1;padding:8px 0;border-radius:8px;border:1px solid #ffffff1c;background:#ffffff0f;color:#eae6f5;font:inherit;font-weight:600;cursor:pointer}}
.btns button:hover{{background:#ffffff1c}}.btns button:last-child{{color:#ff9aa8}}
.foot{{color:#6f6987;font-size:10px;margin:10px 0 0;text-align:center}}
.hint{{fill:#6f6987;font-size:11px}}svg:has(.d:hover) .hint{{display:none}}
</style><div class="w">
<div class="top"><div class="big">{used} <small>/ {allow} credits</small></div><div class="pct">{used_pct:.0}% used</div></div>
<div class="meter"><i style="width:{used_pct:.1}%"></i></div>
<div class="chips">
<div class="chip"><span>Avg / day</span><strong>{avg}</strong></div>
<div class="chip"><span>Peak day</span><strong>{peak_s}</strong></div>
<div class="chip"><span>On pace for</span><strong>{proj} <small style="color:#9d96b5;font-weight:500">{proj_pct:.0}%</small></strong></div>
</div>
<svg width="{W}" height="{H}" viewBox="0 0 {W} {H}"><defs>
<linearGradient id="g" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#ff9a6c"/><stop offset="1" stop-color="#a23fa0"/></linearGradient>
<linearGradient id="t" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#ffc08f"/><stop offset="1" stop-color="#f0538a"/></linearGradient></defs>
<text class="hint" x="{LEFT}" y="-16">Hover a day for details</text>{grid}{average_line}{bars}{ticks}</svg>
<div class="p">{panel}</div></div>"##,
        used = thousands(total),
        allow = thousands(entitlement),
        avg = thousands(average),
        peak_s = thousands(peak),
        proj = thousands(projected),
        proj_pct = projected_pct,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(day: &str, used: f64) -> Sample {
        Sample {
            t: parse_date(day).unwrap() as u64 * 86400 + 3600,
            used,
            entitlement: 4000.0,
            resets: "2026-12-01".into(),
        }
    }

    #[test]
    fn dates_round_trip() {
        assert_eq!(format_date(parse_date("2026-12-14").unwrap()), "2026-12-14");
        assert_eq!(format_date(parse_date("2024-02-29").unwrap()), "2024-02-29");
    }

    #[test]
    fn daily_burn_uses_closing_balance_differences() {
        let samples = [
            sample("2026-11-03", 100.0),
            sample("2026-11-03", 120.0),
            sample("2026-11-04", 150.0),
            sample("2026-11-06", 400.0),
        ];
        let days = month(&samples, "2026-12-01");
        assert_eq!(days.len(), 30);
        assert_eq!(days[0].date, "2026-11-01");
        assert_eq!(days[2].burn, None);
        assert_eq!(days[2].cumulative, Some(120.0));
        assert_eq!(days[3].burn, Some(30.0));
        assert_eq!(days[4].cumulative, None);
        assert_eq!(days[5].burn, Some(250.0));
    }

    #[test]
    fn ignores_other_periods_and_bad_dates() {
        let mut old = sample("2026-10-20", 900.0);
        old.resets = "2026-11-01".into();
        assert!(month(&[old], "2026-12-01")
            .iter()
            .all(|d| d.cumulative.is_none()));
        assert!(month(&[], "garbage").is_empty());
    }
}
