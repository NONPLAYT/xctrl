//! mihomo (Clash.Meta) profile: the generator owns `proxies:` and `proxy-groups:`,
//! the operator's profile supplies the rest verbatim.

use super::{Endpoint, Rendered};
use crate::config::{ClashGroup, ClashProfile};

const SELECTOR: &str = "XCTRL";

pub fn render(eps: &[Endpoint], profile: Option<&ClashProfile>) -> Rendered {
    let selector = profile.map_or(SELECTOR, |p| p.selector.as_str());
    let auto = profile.and_then(|p| p.auto.as_deref());

    let mut out = String::from("proxies:\n");
    let mut names = Vec::new();
    for ep in eps {
        if let Some(block) = proxy(ep) {
            out.push_str(&block);
            out.push('\n');
            names.push(quote(&ep.label()));
        }
    }
    // A group with no members fails to load.
    if names.is_empty() {
        names.push("DIRECT".into());
    }

    out.push_str("proxy-groups:\n");
    let leading = auto.map(quote).into_iter().chain(names.iter().cloned());
    out.push_str(&group(selector, "select", leading));
    if let Some(auto) = auto {
        out.push_str(&group(auto, "url-test", names.iter().cloned()).replacen(
            "    proxies:\n",
            "    tolerance: 150\n    interval: 300\n    url: https://www.gstatic.com/generate_204\n    hidden: true\n    proxies:\n",
            1,
        ));
    }
    for g in profile.map(|p| p.groups.as_slice()).unwrap_or_default() {
        out.push_str(&scheme_group(g, eps, selector));
    }

    match profile {
        Some(p) => {
            out.push('\n');
            out.push_str(p.profile.trim_end());
            out.push('\n');
        }
        None => out.push_str(&format!("rules:\n  - MATCH,{selector}\n")),
    }
    Rendered {
        body: out.into_bytes(),
        content_type: "text/yaml; charset=utf-8",
    }
}

fn group(name: &str, kind: &str, members: impl Iterator<Item = String>) -> String {
    let mut out = format!(
        "  - name: {}\n    type: {kind}\n    proxies:\n",
        quote(name)
    );
    for m in members {
        out.push_str(&format!("      - {m}\n"));
    }
    out
}

/// Only the endpoints of one scheme. Emitted even when empty, pointing at the main
/// selector, because the profile's rules name it unconditionally.
fn scheme_group(g: &ClashGroup, eps: &[Endpoint], selector: &str) -> String {
    let mut members: Vec<String> = eps
        .iter()
        .filter(|ep| ep.scheme == g.scheme && proxy(ep).is_some())
        .map(|ep| quote(&ep.label()))
        .collect();
    if members.is_empty() {
        members.push(quote(selector));
    }
    group(&g.name, "select", members.into_iter())
}

fn proxy(ep: &Endpoint) -> Option<String> {
    let mut kv: Vec<(&str, String)> = vec![("name", quote(&ep.label()))];
    let mut tail = String::new();
    match ep.scheme.as_str() {
        "vless" => {
            kv.push(("type", "vless".into()));
            kv.push(("server", ep.address.clone()));
            kv.push(("port", ep.port.to_string()));
            kv.push(("uuid", quote(&ep.uuid)));
            kv.push(("udp", "true".into()));
            if !ep.param("flow").is_empty() {
                kv.push(("flow", ep.param("flow").into()));
            }
            if ep.is_tls() {
                kv.push(("tls", "true".into()));
                kv.push(("servername", quote(ep.sni())));
                let fp = match ep.param("fp") {
                    "" => "chrome",
                    fp => fp,
                };
                kv.push(("client-fingerprint", fp.into()));
            }
            kv.push(("network", ep.network().into()));
            if ep.network() == "xhttp" {
                tail.push_str(&format!(
                    "\n    xhttp-opts:\n      path: {}",
                    quote(ep.param("path"))
                ));
                if !ep.param("mode").is_empty() {
                    tail.push_str(&format!("\n      mode: {}", ep.param("mode")));
                }
                if let Some(xmux) = ep.extra().and_then(|e| e.get("xmux").cloned()) {
                    tail.push_str("\n      reuse-settings:");
                    for (k, v) in xmux.as_object().into_iter().flatten() {
                        let v = v.as_str().map_or_else(|| v.to_string(), str::to_string);
                        tail.push_str(&format!("\n        {}: {}", kebab(k), quote(&v)));
                    }
                }
            }
            if ep.is_reality() {
                tail.push_str(&format!(
                    // Without this mihomo strips the key share from the hello, which no real browser does.
                    "\n    reality-opts:\n      public-key: {}\n      short-id: {}\n      support-x25519mlkem768: true",
                    quote(ep.param("pbk")),
                    quote(ep.param("sid"))
                ));
            }
        }
        "hysteria2" => {
            kv.push(("type", "hysteria2".into()));
            kv.push(("server", ep.address.clone()));
            kv.push(("port", ep.port.to_string()));
            kv.push(("password", quote(&ep.uuid)));
            kv.push(("sni", quote(ep.sni())));
            for key in ["up", "down"] {
                if !ep.param(key).is_empty() {
                    kv.push((key, quote(&format!("{} Mbps", ep.param(key)))));
                }
            }
            // mihomo splits UDP by this number alone, never by what the server allows.
            if !ep.param("mtu").is_empty() {
                kv.push(("udp-mtu", ep.param("mtu").into()));
            }
            if ep.param("insecure") == "1" {
                kv.push(("skip-cert-verify", "true".into()));
            }
        }
        _ => return None,
    }
    let head = kv
        .iter()
        .enumerate()
        .map(|(i, (k, v))| format!("{}{k}: {v}", if i == 0 { "  - " } else { "    " }))
        .collect::<Vec<_>>()
        .join("\n");
    Some(head + &tail)
}

/// `cMaxReuseTimes` -> `c-max-reuse-times`.
fn kebab(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if c.is_ascii_uppercase() {
            out.push('-');
        }
        out.push(c.to_ascii_lowercase());
    }
    out
}

fn quote(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::subgen::tests::{sample, sample_hysteria};

    fn profile() -> ClashProfile {
        ClashProfile {
            selector: "NEXON".into(),
            auto: Some("\u{26a1}\u{fe0f} Auto".into()),
            groups: vec![ClashGroup {
                name: "NEXON-UDP".into(),
                scheme: "hysteria2".into(),
            }],
            profile: "mode: rule\nrules:\n  - MATCH,NEXON".into(),
        }
    }

    fn rendered(eps: &[Endpoint], profile: Option<&ClashProfile>) -> String {
        String::from_utf8(render(eps, profile).body).unwrap()
    }

    #[test]
    fn vless_over_xhttp_with_reality_and_xmux() {
        let out = rendered(&[sample()], None);
        assert!(out.contains("network: xhttp"));
        assert!(
            out.contains("    xhttp-opts:\n      path: \"/static/media\"\n      mode: packet-up")
        );
        assert!(out.contains("      reuse-settings:\n        c-max-reuse-times: \"32-64\""));
        assert!(out.contains("        max-concurrency: \"2-4\""));
        assert!(out.contains("public-key: \"testpbk\""));
        assert!(out.contains("client-fingerprint: firefox"));
        assert!(!out.contains("flow:"));
    }

    #[test]
    fn hysteria2_has_no_transport_keys() {
        let out = rendered(&[sample_hysteria()], None);
        assert!(out.contains("type: hysteria2"));
        assert!(out.contains("up: \"50 Mbps\""));
        assert!(out.contains("udp-mtu: 1300"));
        for absent in ["network:", "tls: true", "client-fingerprint:"] {
            assert!(!out.contains(absent), "{absent}");
        }
    }

    #[test]
    fn a_profile_document_has_each_top_level_key_once() {
        let out = rendered(&[sample(), sample_hysteria()], Some(&profile()));
        for key in ["proxies:", "proxy-groups:", "rules:", "mode:"] {
            let n = out.matches(&format!("\n{key}")).count() + usize::from(out.starts_with(key));
            assert_eq!(n, 1, "{key}");
        }
        assert!(out.contains("type: url-test"));
        assert!(out.contains("      - \"\u{26a1}\u{fe0f} Auto\"\n      - \"🇸🇪 stockholm\""));
        let udp = out.split("  - name: \"NEXON-UDP\"").nth(1).unwrap();
        assert!(udp.contains("      - \"🇸🇪 stockholm udp\""));
        assert!(!udp.contains("      - \"🇸🇪 stockholm\"\n"));
    }

    #[test]
    fn empty_groups_still_point_somewhere_real() {
        let out = rendered(&[sample()], Some(&profile()));
        let udp = out.split("  - name: \"NEXON-UDP\"").nth(1).unwrap();
        assert!(udp.contains("      - \"NEXON\""));
        assert!(rendered(&[], None).contains("      - DIRECT"));
    }
}
