// ---------------------------------------------------------------------------
// Node's view of a file
// ---------------------------------------------------------------------------

/// Node's view of a file: `stat.size` and `stat.mtimeMs`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FileStat {
    pub size: u64,
    pub mtime_ms: f64,
}

/// Largest timestamp a JS `Date` can hold (`8.64e15` ms).
pub(super) const MAX_TIME_MS: f64 = 8.64e15;

/// `Math.round` (ties toward `+Infinity`, preserves `-0` and non-finite values).
pub(super) fn js_math_round(x: f64) -> f64 {
    if !x.is_finite() || x == 0.0 {
        return x;
    }
    let floor = x.floor();
    if x - floor >= 0.5 {
        floor + 1.0
    } else {
        floor
    }
}

/// `TimeClip`: ToIntegerOrInfinity (truncate toward zero) plus range check.
pub(super) fn time_clip(ms: f64) -> f64 {
    if !ms.is_finite() {
        return f64::NAN;
    }
    let t = ms.trunc();
    if t.abs() > MAX_TIME_MS {
        f64::NAN
    } else {
        t
    }
}

/// `stat.mtime.getTime()`.
///
/// Node 26 builds `Stats#mtime` as `new Date(Math.round(mtimeMs))`
/// (`dateFromMs` in `internal/fs/utils`, which deliberately rounds to dodge the
/// double rounding TimeClip would otherwise apply). So the rule is
/// `TimeClip(Math.round(mtime_ms))` — round half toward `+Infinity`, then
/// truncate toward zero and clip to the `Date` range.
pub fn node_mtime(stat: &FileStat) -> f64 {
    stat_date_ms(stat.mtime_ms)
}

pub(crate) fn stat_date_ms(ms: f64) -> f64 {
    time_clip(js_math_round(ms))
}

/// `etag(stat)` from etag 1.8.1 with a `Stats` argument: `W/"<size hex>-<mtime hex>"`.
pub fn etag(stat: &FileStat) -> String {
    format!(
        "W/\"{:x}-{}\"",
        stat.size,
        js_number_to_hex(node_mtime(stat))
    )
}

/// `Number.prototype.toString(16)` for the integral values `node_mtime` can return.
pub(super) fn js_number_to_hex(v: f64) -> String {
    if v.is_nan() {
        return "NaN".to_string();
    }
    if v == 0.0 {
        return "0".to_string();
    }
    // |v| <= 8.64e15 fits comfortably in i64.
    let n = v as i64;
    if n < 0 {
        format!("-{:x}", n.unsigned_abs())
    } else {
        format!("{n:x}")
    }
}
