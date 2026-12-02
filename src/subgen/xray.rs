//! Xray client JSON: one outbound per endpoint.

use serde_json::{Value, json};

use super::{Endpoint, Rendered};

pub fn render(eps: &[Endpoint]) -> Rendered {
    let outbounds: Vec<Value> = eps.iter().filter_map(outbound).collect();
    Rendered {
        body: serde_json::to_vec_pretty(&json!({ "outbounds": outbounds })).unwrap_or_default(),
        content_type: "application/json; charset=utf-8",
    }
}

fn outbound(ep: &Endpoint) -> Option<Value> {
    match ep.scheme.as_str() {
        "vless" => Some(vless(ep)),
        "hysteria2" => Some(hysteria(ep)),
        _ => None,
    }
}

fn vless(ep: &Endpoint) -> Value {
    let mut stream = json!({ "network": ep.network() });
    if ep.network() == "xhttp" {
        let mut xhttp = json!({ "path": ep.param("path") });
        if !ep.param("mode").is_empty() {
            xhttp["mode"] = json!(ep.param("mode"));
        }
        if let Some(extra) = ep.extra() {
            xhttp["extra"] = extra;
        }
        stream["xhttpSettings"] = xhttp;
    }
    let fingerprint = match ep.param("fp") {
        "" => "chrome",
        fp => fp,
    };
    if ep.is_reality() {
        stream["security"] = json!("reality");
        stream["realitySettings"] = json!({
            "serverName": ep.sni(),
            "publicKey": ep.param("pbk"),
            "shortId": ep.param("sid"),
            "fingerprint": fingerprint,
        });
    } else if ep.is_tls() {
        stream["security"] = json!("tls");
        stream["tlsSettings"] = json!({ "serverName": ep.sni(), "fingerprint": fingerprint });
    }
    json!({
        "tag": ep.label(),
        "protocol": "vless",
        "settings": {
            "vnext": [{
                "address": ep.address,
                "port": ep.port,
                "users": [{ "id": ep.uuid, "encryption": "none", "flow": ep.param("flow") }],
            }],
        },
        "streamSettings": stream,
    })
}

/// Xray spells it "hysteria" and wants `version: 2` in both halves.
fn hysteria(ep: &Endpoint) -> Value {
    let mut stream = json!({
        "network": "hysteria",
        "security": "tls",
        "tlsSettings": {
            "serverName": ep.sni(),
            "alpn": ["h3"],
            "allowInsecure": ep.param("insecure") == "1",
        },
        "hysteriaSettings": { "version": 2, "auth": ep.uuid },
    });
    if !ep.param("up").is_empty() && !ep.param("down").is_empty() {
        stream["finalmask"] = json!({
            "quicParams": {
                "congestion": "brutal",
                "brutalUp": format!("{} mbps", ep.param("up")),
                "brutalDown": format!("{} mbps", ep.param("down")),
            },
        });
    }
    json!({
        "tag": ep.label(),
        "protocol": "hysteria",
        "settings": { "version": 2, "address": ep.address, "port": ep.port },
        "streamSettings": stream,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::subgen::tests::{sample, sample_hysteria};

    fn doc(eps: &[Endpoint]) -> Value {
        serde_json::from_slice(&render(eps).body).unwrap()
    }

    #[test]
    fn an_xhttp_outbound_pins_its_mode_and_carries_xmux() {
        let doc = doc(&[sample()]);
        let stream = &doc["outbounds"][0]["streamSettings"];
        assert_eq!(stream["xhttpSettings"]["path"], "/static/media");
        // Unset, xray reads auto and falls back to stream-one behind REALITY.
        assert_eq!(stream["xhttpSettings"]["mode"], "packet-up");
        assert_eq!(
            stream["xhttpSettings"]["extra"]["xmux"]["maxConcurrency"],
            "2-4"
        );
        assert_eq!(stream["realitySettings"]["fingerprint"], "firefox");
        assert_eq!(
            doc["outbounds"][0]["settings"]["vnext"][0]["users"][0]["flow"],
            ""
        );
    }

    #[test]
    fn renders_a_hysteria_outbound_in_both_halves() {
        let doc = doc(&[sample_hysteria()]);
        let ob = &doc["outbounds"][0];
        assert_eq!(ob["protocol"], "hysteria");
        assert_eq!(ob["settings"]["version"], 2);
        assert_eq!(ob["streamSettings"]["hysteriaSettings"]["version"], 2);
        assert_eq!(
            ob["streamSettings"]["hysteriaSettings"]["auth"],
            "00000000-0000-0000-0000-000000000001"
        );
        let quic = &ob["streamSettings"]["finalmask"]["quicParams"];
        assert_eq!(quic["brutalUp"], "50 mbps");
        assert_eq!(quic["brutalDown"], "100 mbps");
    }
}
