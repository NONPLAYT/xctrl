use base64::prelude::*;

use super::{Endpoint, Rendered};

/// The connection URI for one endpoint, with the label as the fragment.
pub fn uri(ep: &Endpoint) -> String {
    let query: Vec<String> = ep
        .params
        .iter()
        .map(|(k, v)| format!("{k}={}", urlencoding::encode(v)))
        .collect();
    let mut uri = format!("{}://{}@{}:{}", ep.scheme, ep.uuid, ep.address, ep.port);
    if !query.is_empty() {
        uri.push('?');
        uri.push_str(&query.join("&"));
    }
    uri.push('#');
    uri.push_str(&urlencoding::encode(&ep.label()));
    uri
}

pub fn body(eps: &[Endpoint]) -> String {
    eps.iter().map(uri).collect::<Vec<_>>().join("\n")
}

pub fn text(body: String) -> Rendered {
    Rendered {
        body: body.into_bytes(),
        content_type: "text/plain; charset=utf-8",
    }
}

pub fn render(eps: &[Endpoint]) -> Rendered {
    text(body(eps))
}

pub fn render_base64(eps: &[Endpoint]) -> Rendered {
    text(BASE64_STANDARD.encode(body(eps)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::subgen::tests::sample;

    #[test]
    fn an_xhttp_uri_carries_its_transport_and_extra() {
        let uri = uri(&sample());
        assert!(uri.starts_with("vless://00000000-0000-0000-0000-000000000001@203.0.113.7:443?"));
        assert!(uri.contains("type=xhttp"));
        assert!(uri.contains("mode=packet-up"));
        assert!(uri.contains("path=%2Fstatic%2Fmedia"));
        assert!(uri.contains("extra=%7B%22xmux%22"));
        assert!(!uri.contains("flow="));
        assert!(uri.ends_with("stockholm"));
    }
}
