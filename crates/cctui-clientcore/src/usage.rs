#[must_use]
pub fn money(n: f64) -> String {
    format!("${}", crate::format::js_to_fixed(n, 2))
}
