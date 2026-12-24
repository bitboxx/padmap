//! Curves evaluated in raw input coordinates; only analytic forms normalize dead zones.
use serde_json::Value;

pub fn rate(settings: &Value, x: f64) -> f64 {
    let dz = number(settings, "dead_zone", 0.0);
    let outer = number(settings, "outer_dead_zone", 0.0);
    if x < dz || x == 0.0 {
        return 0.0;
    }
    let x = if x >= 1.0 - outer { 1.0 } else { x };
    let c = settings
        .get("curve_px_per_s")
        .or_else(|| settings.get("curve_notches_per_s"))
        .unwrap_or(settings);
    if let Some(p) = c.get("points").and_then(Value::as_array) {
        let p: Vec<(f64, f64)> = p
            .iter()
            .map(|p| (p[0].as_f64().unwrap(), p[1].as_f64().unwrap()))
            .collect();
        return points(&p, x);
    }
    let u = ((x - dz) / (1.0 - dz - outer)).clamp(0.0, 1.0);
    let max = number(c, "max", 0.0);
    if let Some(k) = c.get("expo").and_then(Value::as_f64) {
        max * ((1.0 - k) * u + k * u * u * u)
    } else {
        let min = number(c, "min", 0.0);
        min + (max - min) * u.powf(number(c, "power", 1.0))
    }
}

pub fn number(v: &Value, key: &str, default: f64) -> f64 {
    v.get(key).and_then(Value::as_f64).unwrap_or(default)
}

/// Fritsch–Carlson tangent limiting on cubic Hermite segments.
pub fn points(p: &[(f64, f64)], x: f64) -> f64 {
    if p.is_empty() || x < p[0].0 {
        return 0.0;
    }
    let n = p.len();
    if n == 1 || x >= p[n - 1].0 {
        return p[n - 1].1;
    }
    let d: Vec<f64> = p
        .windows(2)
        .map(|w| (w[1].1 - w[0].1) / (w[1].0 - w[0].0))
        .collect();
    let mut m = vec![0.0; n];
    m[0] = d[0];
    m[n - 1] = d[n - 2];
    for i in 1..n - 1 {
        m[i] = if d[i - 1] * d[i] <= 0.0 {
            0.0
        } else {
            (d[i - 1] + d[i]) / 2.0
        };
    }
    for i in 0..n - 1 {
        if d[i] == 0.0 {
            m[i] = 0.0;
            m[i + 1] = 0.0;
        } else {
            let a = m[i] / d[i];
            let b = m[i + 1] / d[i];
            let s = a * a + b * b;
            if s > 9.0 {
                let t = 3.0 / s.sqrt();
                m[i] = t * a * d[i];
                m[i + 1] = t * b * d[i];
            }
        }
    }
    let i = p.windows(2).position(|w| x < w[1].0).unwrap();
    let h = p[i + 1].0 - p[i].0;
    let t = (x - p[i].0) / h;
    (2.0 * t.powi(3) - 3.0 * t * t + 1.0) * p[i].1
        + (t.powi(3) - 2.0 * t * t + t) * h * m[i]
        + (-2.0 * t.powi(3) + 3.0 * t * t) * p[i + 1].1
        + (t.powi(3) - t * t) * h * m[i + 1]
}
