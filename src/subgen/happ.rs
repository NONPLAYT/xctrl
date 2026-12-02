use base64::prelude::*;

use super::{Endpoint, Rendered, links};

pub fn routing_link(profile: &str) -> String {
    // Unpadded: Happ's decoder chokes on a trailing '='.
    format!(
        "happ://routing/onadd/{}",
        BASE64_STANDARD_NO_PAD.encode(profile)
    )
}

pub fn render(routing: Option<String>, eps: &[Endpoint]) -> Rendered {
    let links = links::body(eps);
    let plain = match routing {
        Some(profile) => format!("{}\n{links}", routing_link(&profile)),
        None => links,
    };
    links::text(BASE64_STANDARD.encode(plain))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::subgen::tests::sample;

    #[test]
    fn the_routing_profile_leads_the_link_list() {
        let out = render(Some(r#"{"Name":"Test"}"#.into()), &[sample()]);
        let plain = String::from_utf8(BASE64_STANDARD.decode(out.body).unwrap()).unwrap();
        let mut lines = plain.lines();
        let first = lines.next().unwrap();
        let payload = first.strip_prefix("happ://routing/onadd/").unwrap();
        assert!(!payload.ends_with('='));
        assert_eq!(
            BASE64_STANDARD_NO_PAD.decode(payload).unwrap(),
            br#"{"Name":"Test"}"#
        );
        assert!(lines.next().unwrap().starts_with("vless://"));
    }
}
