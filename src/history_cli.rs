fn duration_minutes(s: &str) -> Option<u64> {
    let (num, unit) = s.split_at_checked(s.len().checked_sub(1)?)?;
    let n = num.parse::<u64>().ok()?.checked_mul(match unit {
        "m" => 1,
        "h" => 60,
        "d" => 1440,
        _ => return None,
    })?;
    (1..=10080).contains(&n).then_some(n)
}
fn history_cli(
    dir: &Path,
    minutes: u64,
    compare: bool,
    versions: bool,
    clear: bool,
    json: bool,
) -> i32 {
    let req = Json::Object(vec![
        (
            "op".into(),
            Json::Str(if clear { "clear_history" } else { "history" }.into()),
        ),
        ("minutes".into(), Json::Int(minutes as i64)),
    ]);
    let Ok(resp) = rpc_call(dir, &req, 3000) else {
        sys::err("stats: history unavailable");
        return 1;
    };
    if resp.get_bool("ok") != Some(true) {
        sys::err("stats: daemon rejected history request");
        return 1;
    }
    if json {
        sys::write_all(1, format!("{}\n", resp.to_json_string()).as_bytes());
        return 0;
    }
    if clear {
        return 0;
    }
    fn summary(j: &Json) -> String {
        let n = |k: &str| j.get_u64(k).unwrap_or_default();
        let pct = |k: &str| percent_text(j, k);
        format!("{} invocations · M1 {} · M2 {} · external {} · blocked {} · fallback {} · CPU {:.3}s · wall {:.3}s · gate {:.3}s",n("calls"),pct("m1"),pct("m2"),n("rush_ext"),n("blocked"),n("fallbacks"),n("cpu_us") as f64/1e6,n("wall_us") as f64/1e6,n("gate_wait_us") as f64/1e6)
    }
    fn requests(j: &Json) -> Option<String> {
        let r = j.get("requests")?;
        let n = |k: &str| r.get_u64(k).unwrap_or_default();
        Some(format!(
            "requests {} · M1 {} · M2 {} · external {} · blocked {} · fallback {} · outer {} · bypass {}",
            n("total"), percent_text(r, "m1"), percent_text(r, "m2"), n("rush_ext"),
            n("blocked"), n("fallback"), n("outer"), n("bypass")
        ))
    }
    let mut out = String::new();
    for key in ["current", "previous"] {
        if key == "previous" && !compare {
            break;
        }
        let Some(j) = resp.get(key) else { return 1 };
        out += &format!(
            "{key} · coverage {}/{} min\n{}\n{}\n",
            j.get_u64("covered").unwrap_or_default(),
            j.get_u64("minutes").unwrap_or_default(),
            summary(j),
            requests(j).unwrap_or("requests N/A".into())
        );
        if let Some(rows) = j.get("versions").and_then(Json::as_array) {
            for row in rows {
                out += &format!(
                    "client {} · daemon {}",
                    row.get_str("client").unwrap_or_default(),
                    row.get_str("daemon").unwrap_or_default()
                );
                if versions || rows.len() > 1 {
                    if let Some(v) = row.get("stats") {
                        out += &format!(" · {}", summary(v));
                        if let Some(r) = requests(v) {
                            out += &format!(" · {r}")
                        }
                    }
                }
                out.push('\n');
            }
        }
        if let Some(r) = j.get("reasons") {
            out += &format!("Fallback reasons {}\n", r.to_json_string())
        }
    }
    if compare {
        for k in ["m1", "m2"] {
            if let (Some(a), Some(b)) = (
                resp.get("current").and_then(|j| j.get_f64(k)),
                resp.get("previous").and_then(|j| j.get_f64(k)),
            ) {
                out += &format!("{k} {:+.1} pp\n", a - b)
            }
            let share = |window: &str| resp.get(window)?.get("requests")?.get_f64(k);
            if let (Some(a), Some(b)) = (share("current"), share("previous")) {
                out += &format!("requests {k} {:+.1} pp\n", a - b)
            }
        }
    }
    sys::write_all(1, out.as_bytes());
    0
}
