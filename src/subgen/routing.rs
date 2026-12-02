use serde_json::{Map, Value};

/// A Happ/Incy routing profile, stamped so clients take it as newer than what they hold.
pub fn profile(base: &Map<String, Value>, stamp: i64) -> String {
    let mut profile = base.clone();
    profile.insert("LastUpdated".into(), Value::String(stamp.to_string()));
    Value::Object(profile).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn last_updated_is_a_string_of_the_stamp() {
        let base = serde_json::json!({ "Name": "Test", "LastUpdated": "1" });
        let out: Value = serde_json::from_str(&profile(base.as_object().unwrap(), 42)).unwrap();
        assert_eq!(out["LastUpdated"], "42");
        assert_eq!(out["Name"], "Test");
    }
}
