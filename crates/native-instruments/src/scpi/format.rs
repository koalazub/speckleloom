pub fn format_scpi_number(value: f64) -> String {
    if value == 0.0 {
        return "0".to_owned();
    }
    let abs = value.abs();
    if !(1e-4..1e9).contains(&abs) {
        let scientific = format!("{value:.9e}");
        if let Some((mantissa, exponent)) = scientific.split_once('e') {
            let trimmed_mantissa = mantissa.trim_end_matches('0').trim_end_matches('.');
            return format!("{trimmed_mantissa}e{exponent}");
        }
        return scientific;
    }
    let formatted = format!("{value:.10}");
    let trimmed = formatted.trim_end_matches('0').trim_end_matches('.');
    if trimmed == "-0" {
        "0".to_owned()
    } else {
        trimmed.to_owned()
    }
}

pub(crate) fn float_near(left: f64, right: f64, rel_tol: f64) -> bool {
    let tol = rel_tol.max(left.abs().max(right.abs()) * rel_tol);
    (left - right).abs() <= tol
}
