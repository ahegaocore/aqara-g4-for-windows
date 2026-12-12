//! Aqara legacy RPC cloud client. Port of aqara_p2p/cloud_client.py
//! (login, device list, camera P2P info/sign). Sync ureq + rustls.

use base64::{engine::general_purpose::STANDARD, Engine};
use rsa::{pkcs1v15::Pkcs1v15Encrypt, RsaPublicKey};
use serde_json::{json, Value};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, thiserror::Error)]
pub enum CloudError {
    #[error("unknown Aqara region {0}")]
    Region(String),
    #[error("Aqara cloud error code {0}: {1}")]
    Api(String, String),
    #[error("HTTP: {0}")]
    Http(String),
    #[error("bad cloud response: {0}")]
    BadResponse(String),
}

pub struct Area {
    pub server: &'static str,
    pub appid: &'static str,
    pub appkey: &'static str,
}

// Embedded per-region app credentials, documented across open-source
// projects (same values as the Python prototype). Not user secrets.
pub fn area(region: &str) -> Result<Area, CloudError> {
    Ok(match region {
        "EU" | "AF" => Area { server: "https://rpc-ger.aqara.com", appid: "7be1984f0556276133336839", appkey: "Jddz01kIORDYrBzqGYgpUXKBnIHfW8E3" },
        "US" | "HMT" | "OTHER" => Area { server: "https://aiot-rpc-usa.aqara.com", appid: "7be1984f0556276133336839", appkey: "Jddz01kIORDYrBzqGYgpUXKBnIHfW8E3" },
        "CN" => Area { server: "https://aiot-rpc.aqara.cn", appid: "94549908487478b220992a70", appkey: "Jddz01kIORDYrBzqGYgpUXKBnIHfW8E3" },
        "RU" => Area { server: "https://rpc-ru.aqara.com", appid: "94549908487478b220992a70", appkey: "euGhPe2rcmxwculATNj45eEtnd50zp0I" },
        "KR" | "JP" => Area { server: "https://rpc-kr.aqara.com", appid: "94549908487478b220992a70", appkey: "euGhPe2rcmxwculATNj45eEtnd50zp0I" },
        "AU" | "ME" => Area { server: "https://rpc-au.aqara.com", appid: "7be1984f0556276133336839", appkey: "Jddz01kIORDYrBzqGYgpUXKBnIHfW8E3" },
        other => return Err(CloudError::Region(other.to_string())),
    })
}

pub const REGIONS: &[&str] = &["EU", "US", "CN", "RU", "KR", "JP", "AU", "AF", "ME", "OTHER"];

const AQARA_PUBLIC_KEY_PEM: &str = "-----BEGIN PUBLIC KEY-----\nMIGfMA0GCSqGSIb3DQEBAQUAA4GNADCBiQKBgQCG46slB57013JJs4Vvj5cVyMpR\n9b+B2F+YJU6qhBEYbiEmIdWpFPpOuBikDs2FcPS19MiWq1IrmxJtkICGurqImRUt\n4lP688IWlEmqHfSxSRf2+aH0cH8VWZ2OaZn5DWSIHIPBF2kxM71q8stmoYiV0oZs\nrZzBHsMuBwA4LQdxBwIDAQAB\n-----END PUBLIC KEY-----";

pub struct Tokens {
    pub user_id: String,
    pub token: String,
}

pub struct CloudClient {
    region: String,
    area: Area,
    phone_id: String,
}

fn md5_hex(data: &[u8]) -> String {
    format!("{:x}", md5::compute(data))
}

impl CloudClient {
    pub fn new(region: &str) -> Result<Self, CloudError> {
        Ok(Self {
            region: region.to_string(),
            area: area(region)?,
            phone_id: md5_hex(format!("{:?}", SystemTime::now()).as_bytes()).to_uppercase(),
        })
    }

    fn encrypt_password(password: &str) -> Result<String, CloudError> {
        use rsa::pkcs8::DecodePublicKey;
        let pubkey = RsaPublicKey::from_public_key_pem(AQARA_PUBLIC_KEY_PEM)
            .map_err(|e| CloudError::BadResponse(e.to_string()))?;
        let md5_hex = md5_hex(password.as_bytes());
        let ct = pubkey
            .encrypt(&mut rand::thread_rng(), Pkcs1v15Encrypt, md5_hex.as_bytes())
            .map_err(|e| CloudError::BadResponse(e.to_string()))?;
        Ok(STANDARD.encode(ct))
    }

    fn signed(&self, method: &str, path: &str, sign_source: &str, body: Option<&str>, token: Option<&str>) -> Result<Value, CloudError> {
        let nonce = md5_hex(format!("{:?}{}", SystemTime::now(), sign_source.len()).as_bytes());
        let ts_ms = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis().to_string();
        let source = match token {
            Some(t) => format!("Appid={}&Nonce={}&Time={}&Token={}&{}&{}", self.area.appid, nonce, ts_ms, t, sign_source, self.area.appkey),
            None => format!("Appid={}&Nonce={}&Time={}&{}&{}", self.area.appid, nonce, ts_ms, sign_source, self.area.appkey),
        };
        let sign = md5_hex(source.as_bytes());
        let url = format!("{}{}", self.area.server, path);
        let mut req = match method {
            "GET" => ureq::get(&url),
            _ => ureq::post(&url),
        }
        .set("Area", &self.region)
        .set("Appid", self.area.appid)
        .set("Nonce", &nonce)
        .set("Time", &ts_ms)
        .set("Sign", &sign)
        .set("PhoneId", &self.phone_id)
        .set("Content-Type", "application/json");
        if let Some(t) = token {
            req = req.set("Token", t);
        }
        let resp = match body {
            Some(b) => req.send_string(b),
            None => req.call(),
        }
        .map_err(|e| CloudError::Http(e.to_string()))?;
        let payload: Value = resp.into_json().map_err(|e| CloudError::Http(e.to_string()))?;
        let code = payload.get("code").map(|c| c.to_string()).unwrap_or_default();
        if code != "0" {
            return Err(CloudError::Api(code, payload.get("message").and_then(|m| m.as_str()).unwrap_or("").to_string()));
        }
        Ok(payload.get("result").cloned().unwrap_or(Value::Null))
    }

    pub fn login(&self, email: &str, password: &str) -> Result<Tokens, CloudError> {
        // Body spacing must match Python json.dumps default (signed verbatim).
        let body = format!(
            "{{\"account\": {}, \"encryptType\": 2, \"password\": {}}}",
            serde_json::to_string(email).unwrap(),
            serde_json::to_string(&Self::encrypt_password(password)?).unwrap()
        );
        let result = self.signed("POST", "/app/v1.0/lumi/user/login", &body, Some(&body), None)?;
        Ok(Tokens {
            user_id: result["userId"].as_str().unwrap_or_default().to_string(),
            token: result["token"].as_str().unwrap_or_default().to_string(),
        })
    }

    pub fn device_list(&self, token: &str) -> Result<Vec<Value>, CloudError> {
        let query = "size=300&startIndex=0";
        let result = self.signed("GET", &format!("/app/v1.0/lumi/app/position/device/query?{query}"), query, None, Some(token))?;
        Ok(result["devices"].as_array().cloned().unwrap_or_default())
    }

    pub fn camera_p2p_info(&self, token: &str, did: &str) -> Result<Value, CloudError> {
        let query = format!("did={did}");
        self.signed("GET", &format!("/app/v1.0/lumi/devex/camera/p2p/info?{query}"), &query, None, Some(token))
    }

    pub fn camera_p2p_sign(&self, token: &str, did: &str, app_pub_hex: &str) -> Result<Value, CloudError> {
        let body = format!(
            "{{\"devPwd\": \"\", \"did\": {}, \"p2pAppPublicKey\": {}}}",
            serde_json::to_string(did).unwrap(),
            serde_json::to_string(app_pub_hex).unwrap()
        );
        self.signed("POST", "/app/v1.0/lumi/devex/camera/p2p/sign", &body, Some(&body), Some(token))
    }

    /// Extended device metadata (read-only panel). Port of
    /// cloud_client.py query_device_detail; sign source is the raw
    /// alphabetical query string, sent unencoded on the URL.
    pub fn device_detail(&self, token: &str, did: &str) -> Result<Value, CloudError> {
        let dids_json = format!("[{}]", serde_json::to_string(did).unwrap());
        let query = format!("area={}&dids={}", self.region, dids_json);
        let result = self.signed(
            "GET",
            &format!("/app/v1.0/lumi/app/dev/query/detail?{query}"),
            &query,
            None,
            Some(token),
        )?;
        Ok(result
            .as_array()
            .and_then(|a| a.first().cloned())
            .unwrap_or_else(|| json!({})))
    }

    /// Per-trait introspection (read-only). Body spacing matches
    /// Python json.dumps default, signed verbatim.
    pub fn device_traits(
        &self,
        token: &str,
        did: &str,
        paths: &[&str],
    ) -> Result<Vec<Value>, CloudError> {
        // Python dict order: deviceId, traits; needParam last. Trait
        // dict order in Python: path, needSubscribe.
        let traits: Vec<String> = paths
            .iter()
            .map(|p| {
                format!(
                    "{{\"path\": {}, \"needSubscribe\": true}}",
                    serde_json::to_string(p).unwrap()
                )
            })
            .collect();
        let body = format!(
            "{{\"devices\": [{{\"deviceId\": {}, \"traits\": [{}]}}], \"needParam\": true}}",
            serde_json::to_string(did).unwrap(),
            traits.join(", ")
        );
        let result = self.signed(
            "POST",
            "/app/v1.0/lumi/app/qlink/trait/read",
            &body,
            Some(&body),
            Some(token),
        )?;
        Ok(result
            .as_array()
            .and_then(|a| a.first())
            .and_then(|d| d.get("traits"))
            .and_then(|t| t.as_array().cloned())
            .unwrap_or_default())
    }

    /// Setting/event values by resource ID (read-only).
    pub fn resources_by_rid(
        &self,
        token: &str,
        did: &str,
        rids: &[&str],
    ) -> Result<std::collections::HashMap<String, Value>, CloudError> {
        let options: Vec<String> = rids
            .iter()
            .map(|r| serde_json::to_string(r).unwrap())
            .collect();
        let body = format!(
            "{{\"data\": [{{\"options\": [{}], \"subjectId\": {}}}]}}",
            options.join(", "),
            serde_json::to_string(did).unwrap()
        );
        let result = self.signed(
            "POST",
            "/app/v1.0/lumi/res/query/by/resourceId",
            &body,
            Some(&body),
            Some(token),
        )?;
        let mut values = std::collections::HashMap::new();
        if let Some(items) = result.as_array() {
            for item in items {
                if let (Some(rid), Some(value)) = (
                    item.get("resourceId").and_then(|v| v.as_str()),
                    item.get("value"),
                ) {
                    values.insert(rid.to_string(), value.clone());
                }
            }
        }
        Ok(values)
    }
}
