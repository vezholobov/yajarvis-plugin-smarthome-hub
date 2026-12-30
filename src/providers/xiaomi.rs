//! Xiaomi Home (MIoT Cloud): чтение кэша официального плагина + облачный список устройств,
//! опрос свойств и управление через подписанные RC4/SHA1 запросы к api.io.mi.com.

use crate::http_client::{url_encode, HttpClient};
use crate::model::{Device, Metric};
use crate::secrets::XiaomiAuth;
use base64::{engine::general_purpose::STANDARD, Engine as _};
use ring::rand::{SecureRandom, SystemRandom};
use serde::Deserialize;
use serde_json::{json, Value};
use sha1::Digest as _;
use sha2::Sha256;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const REGIONS_ALL: &[&str] = &["ru", "cn", "de", "sg", "us"];

#[derive(Clone, Default, Deserialize)]
#[serde(default)]
struct CachedProp {
    name: String,
    siid: u32,
    piid: u32,
    format: String,
    access: String,
    range: Vec<Value>,
    values: Vec<String>,
    unit: String,
}

#[derive(Clone, Default, Deserialize)]
#[serde(default)]
struct CachedAction {
    name: String,
    siid: u32,
    aiid: u32,
    #[serde(default)]
    r#in: Vec<u32>,
}

#[derive(Clone, Default, Deserialize)]
#[serde(default)]
struct CachedDevice {
    did: String,
    name: String,
    room: String,
    region: String,
    model: String,
    #[serde(rename = "type")]
    kind: String,
    online: bool,
    props: Vec<CachedProp>,
    actions: Vec<CachedAction>,
}

pub struct XiaomiProvider<'a> {
    auth: &'a XiaomiAuth,
    jarvis_dir: &'a Path,
    client: &'a HttpClient,
}

impl<'a> XiaomiProvider<'a> {
    pub fn new(auth: &'a XiaomiAuth, jarvis_dir: &'a Path, client: &'a HttpClient) -> Self {
        Self {
            auth,
            jarvis_dir,
            client,
        }
    }

    pub fn fetch(&self) -> Result<Vec<Device>, String> {
        let mut cached = self.load_cache();

        // Если кэш официального плагина Xiaomi пуст (например, на Стрит), забираем список из облака напрямую.
        if cached.is_empty() {
            cached = self.fetch_cloud_devices()?;
        } else {
            // Быстро обновляем статус online/room из облака если получается, не ломая кэш при сбое сети.
            if let Ok(live_map) = self.fetch_online_status(&cached) {
                for d in &mut cached {
                    if let Some((online, room)) = live_map.get(&d.did) {
                        d.online = *online;
                        if d.room.is_empty() && !room.is_empty() {
                            d.room = room.clone();
                        }
                    }
                }
            }
        }

        // Опрашиваем живые значения ключевых свойств (питание, влажность, температура, заряд, PM2.5) батчом по региону.
        let live_props = self.poll_live_properties(&cached);

        let mut out = Vec::with_capacity(cached.len());
        for cd in cached {
            out.push(self.to_device(&cd, &live_props));
        }
        Ok(out)
    }

    fn load_cache(&self) -> Vec<CachedDevice> {
        let paths = [
            self.jarvis_dir
                .join("plugins/xiaomi/data/xiaomi-devices.json"),
            self.jarvis_dir
                .join("plugins/home/data/xiaomi-devices.json"),
            self.jarvis_dir.join("xiaomi-devices.json"),
        ];
        for path in paths {
            if let Ok(text) = fs::read_to_string(&path) {
                if let Ok(list) = serde_json::from_str::<Vec<CachedDevice>>(&text) {
                    if !list.is_empty() {
                        return list;
                    }
                }
            }
        }
        Vec::new()
    }

    fn fetch_cloud_devices(&self) -> Result<Vec<CachedDevice>, String> {
        let mut regions = self.auth.regions();
        if regions.is_empty() {
            regions = REGIONS_ALL.iter().map(|s| s.to_string()).collect();
        }
        let mut all = Vec::new();
        let mut seen = HashSet::new();
        let mut last_err = String::new();
        let mut ok_any = false;

        for region in regions {
            match self.regional_devices(&region) {
                Ok(list) => {
                    ok_any = true;
                    for d in list {
                        if seen.insert(d.did.clone()) {
                            all.push(d);
                        }
                    }
                }
                Err(e) => {
                    last_err = e;
                }
            }
        }
        if !ok_any && !last_err.is_empty() {
            return Err(last_err);
        }
        Ok(all)
    }

    fn fetch_online_status(
        &self,
        cached: &[CachedDevice],
    ) -> Result<HashMap<String, (bool, String)>, String> {
        let mut regions: Vec<String> = cached
            .iter()
            .map(|d| d.region.clone())
            .filter(|r| !r.is_empty())
            .collect();
        regions.sort();
        regions.dedup();
        if regions.is_empty() {
            regions = self.auth.regions();
        }
        let mut map = HashMap::new();
        for region in regions {
            if let Ok(list) = self.regional_devices(&region) {
                for d in list {
                    map.insert(d.did, (d.online, d.room));
                }
            }
        }
        Ok(map)
    }

    fn regional_devices(&self, region: &str) -> Result<Vec<CachedDevice>, String> {
        let homes = self.call(
            region,
            "/v2/homeroom/gethome",
            &json!({
                "fg": true,
                "fetch_share": true,
                "fetch_share_dev": true,
                "limit": 300,
                "app_ver": 7
            }),
        )?;
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        let Some(homelist) = homes.get("homelist").and_then(Value::as_array) else {
            return Ok(out);
        };
        for home in homelist.iter().take(50) {
            let Some(home_id) = as_u64(&home["id"]) else {
                continue;
            };
            let uid = as_u64(&home["uid"]).unwrap_or(0);
            let mut rooms = HashMap::new();
            if let Some(rlist) = home.get("roomlist").and_then(Value::as_array) {
                for r in rlist {
                    let rname = r
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    if let Some(dids) = r.get("dids").and_then(Value::as_array) {
                        for did in dids {
                            if let Some(s) = did.as_str() {
                                rooms.insert(s.to_string(), rname.clone());
                            }
                        }
                    }
                }
            }
            let list = self.call(
                region,
                "/v2/home/home_device_list",
                &json!({
                    "home_owner": uid,
                    "home_id": home_id,
                    "limit": 200,
                    "get_split_device": true,
                    "support_smart_home": true
                }),
            )?;
            if let Some(items) = list.get("device_info").and_then(Value::as_array) {
                for item in items.iter().take(200) {
                    let did = item
                        .get("did")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    if did.is_empty() || !seen.insert(did.clone()) {
                        continue;
                    }
                    let model = item
                        .get("model")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let spec_type = item
                        .get("spec_type")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let kind = infer_kind_from_model(&spec_type, &model);
                    out.push(CachedDevice {
                        room: rooms.get(&did).cloned().unwrap_or_default(),
                        did,
                        name: item
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or("Xiaomi")
                            .trim()
                            .to_string(),
                        region: region.to_string(),
                        model,
                        kind,
                        online: item.get("isOnline").and_then(Value::as_bool).unwrap_or(false),
                        props: Vec::new(),
                        actions: Vec::new(),
                    });
                }
            }
        }
        Ok(out)
    }

    fn poll_live_properties(&self, devices: &[CachedDevice]) -> HashMap<(String, u32, u32), Value> {
        let mut out = HashMap::new();
        let mut by_region: HashMap<String, Vec<Value>> = HashMap::new();

        for d in devices {
            if !d.online || d.props.is_empty() {
                continue;
            }
            let region = if d.region.is_empty() {
                "cn".to_string()
            } else {
                d.region.clone()
            };
            let entry = by_region.entry(region).or_default();
            for p in &d.props {
                if !p.access.contains('r') {
                    continue;
                }
                if is_interesting_prop(&p.name) {
                    entry.push(json!({
                        "did": d.did,
                        "siid": p.siid,
                        "piid": p.piid
                    }));
                }
            }
        }

        for (region, params) in by_region {
            for chunk in params.chunks(25) {
                if let Ok(resp) = self.call(&region, "/miotspec/prop/get", &json!({ "params": chunk })) {
                    if let Some(arr) = resp.as_array() {
                        for item in arr {
                            if item.get("code").and_then(Value::as_i64) == Some(0) {
                                if let (Some(did), Some(siid), Some(piid), Some(val)) = (
                                    item.get("did").and_then(Value::as_str),
                                    item.get("siid").and_then(Value::as_u64),
                                    item.get("piid").and_then(Value::as_u64),
                                    item.get("value"),
                                ) {
                                    out.insert((did.to_string(), siid as u32, piid as u32), val.clone());
                                }
                            }
                        }
                    }
                }
            }
        }
        out
    }

    fn to_device(
        &self,
        cd: &CachedDevice,
        live: &HashMap<(String, u32, u32), Value>,
    ) -> Device {
        let kind = map_xiaomi_kind(&cd.kind, &cd.model, &cd.name);
        let power_prop = find_power_prop(&cd.props);
        let brightness_prop = find_prop(&cd.props, &["light.brightness", "brightness"]);
        let start_action = find_action(&cd.actions, &["start-sweep", "start-clean", "start"]);
        let stop_action = find_action(&cd.actions, &["stop-sweeping", "pause", "stop"]);
        let dock_action = find_action(&cd.actions, &["start-charge", "charge", "home"]);

        let mut on = power_prop.and_then(|p| {
            live.get(&(cd.did.clone(), p.siid, p.piid))
                .and_then(Value::as_bool)
        });
        let brightness = brightness_prop.and_then(|p| {
            live.get(&(cd.did.clone(), p.siid, p.piid))
                .and_then(Value::as_u64)
                .map(|v| v.min(100) as u32)
        });

        let mut metrics = Vec::new();
        for p in &cd.props {
            let Some(val) = live.get(&(cd.did.clone(), p.siid, p.piid)) else {
                continue;
            };
            let lower = p.name.to_ascii_lowercase();
            let mapped = if lower.contains("temperature") && !lower.contains("color") {
                Some(("temperature", "Температура", "°C"))
            } else if lower.contains("relative-humidity") || lower.ends_with(".humidity") {
                Some(("humidity", "Влажность", "%"))
            } else if lower.contains("battery-level") {
                Some(("battery", "Заряд", "%"))
            } else if lower.contains("water-level") {
                Some(("water_level", "Вода", "%"))
            } else if lower.contains("pm2.5") || lower.contains("pm25") {
                Some(("pm25", "PM2.5", "мкг/м³"))
            } else if lower.contains("connected-device-number") {
                Some(("clients", "Клиентов", ""))
            } else {
                None
            };
            if let Some((key, label, unit)) = mapped {
                if !metrics.iter().any(|m: &Metric| m.key == key) {
                    let raw = val.as_f64();
                    let text = match val {
                        Value::Number(n) => {
                            if let Some(f) = n.as_f64() {
                                if (f - f.round()).abs() < 0.05 {
                                    format!("{:.0}", f.round())
                                } else {
                                    format!("{:.1}", f)
                                }
                            } else {
                                n.to_string()
                            }
                        }
                        Value::String(s) => s.clone(),
                        _ => continue,
                    };
                    metrics.push(Metric {
                        key: key.into(),
                        label: label.into(),
                        value: text,
                        unit: unit.into(),
                        raw,
                    });
                }
            }
        }

        // Для пылесосов статус "убирает" может определяться по vacuum.status или наличию start/stop action
        if kind == "vacuum" && on.is_none() && start_action.is_some() {
            let status_val = cd
                .props
                .iter()
                .find(|p| p.name == "vacuum.status")
                .and_then(|p| live.get(&(cd.did.clone(), p.siid, p.piid)))
                .and_then(Value::as_i64);
            // Обычно 2 = cleaning/sweeping в MIoT
            on = Some(matches!(status_val, Some(2 | 5 | 6)));
        }

        let can_toggle = power_prop.is_some() || (kind == "vacuum" && start_action.is_some());
        let can_pause = kind == "vacuum" && stop_action.is_some();
        let can_dock = kind == "vacuum" && dock_action.is_some();
        let controllable = can_toggle || can_pause || can_dock || brightness_prop.is_some();

        let meta = json!({
            "region": if cd.region.is_empty() { "cn" } else { cd.region.as_str() },
            "model": cd.model,
            "power": power_prop.map(|p| json!({"siid": p.siid, "piid": p.piid})),
            "brightness": brightness_prop.map(|p| json!({"siid": p.siid, "piid": p.piid})),
            "start": start_action.map(|a| json!({"siid": a.siid, "aiid": a.aiid})),
            "stop": stop_action.map(|a| json!({"siid": a.siid, "aiid": a.aiid})),
            "dock": dock_action.map(|a| json!({"siid": a.siid, "aiid": a.aiid})),
        });

        let mut dev = Device {
            id: format!("xiaomi:{}", cd.did),
            provider: "xiaomi".into(),
            provider_label: "Xiaomi".into(),
            external_id: cd.did.clone(),
            name: cd.name.trim().to_string(),
            room: cd.room.trim().to_string(),
            kind,
            online: cd.online,
            on,
            paused: None,
            controllable,
            can_toggle,
            can_pause,
            can_dock,
            brightness,
            temp_k: None,
            target_temp: None,
            temp_min: None,
            temp_max: None,
            temp_step: None,
            mode_instance: None,
            mode: None,
            modes: Vec::new(),
            toggles: Vec::new(),
            metrics,
            subtitle: String::new(),
            linked_providers: Vec::new(),
            meta,
        };
        dev.rebuild_subtitle();
        dev
    }

    pub fn control(&self, device: &Device, cmd: &str, value: &Value) -> Result<String, String> {
        let region = device
            .meta
            .get("region")
            .and_then(Value::as_str)
            .unwrap_or("cn");
        let did = &device.external_id;

        match cmd {
            "power" => {
                let want_on = value
                    .as_bool()
                    .unwrap_or_else(|| !device.on.unwrap_or(false));
                if let Some(p) = device.meta.get("power").filter(|v| v.is_object()) {
                    let siid = p["siid"].as_u64().unwrap_or(0);
                    let piid = p["piid"].as_u64().unwrap_or(0);
                    let res = self.call(
                        region,
                        "/miotspec/prop/set",
                        &json!({
                            "params": [{
                                "did": did,
                                "siid": siid,
                                "piid": piid,
                                "value": want_on
                            }]
                        }),
                    )?;
                    confirm_set(&res)?;
                    return Ok(format!(
                        "{}: {}",
                        device.name,
                        if want_on { "включено" } else { "выключено" }
                    ));
                }
                if device.kind == "vacuum" {
                    let key = if want_on { "start" } else { "stop" };
                    if let Some(a) = device.meta.get(key).filter(|v| v.is_object()) {
                        let res = self.call(
                            region,
                            "/miotspec/action",
                            &json!({
                                "params": {
                                    "did": did,
                                    "siid": a["siid"].as_u64().unwrap_or(0),
                                    "aiid": a["aiid"].as_u64().unwrap_or(0),
                                    "in": []
                                }
                            }),
                        )?;
                        confirm_action(&res)?;
                        return Ok(format!(
                            "{}: {}",
                            device.name,
                            if want_on { "запущен" } else { "остановлен" }
                        ));
                    }
                }
                Err("Устройство Xiaomi не поддерживает переключение питания".into())
            }
            "pause" => {
                if let Some(a) = device.meta.get("stop").filter(|v| v.is_object()) {
                    let res = self.call(
                        region,
                        "/miotspec/action",
                        &json!({
                            "params": {
                                "did": did,
                                "siid": a["siid"].as_u64().unwrap_or(0),
                                "aiid": a["aiid"].as_u64().unwrap_or(0),
                                "in": []
                            }
                        }),
                    )?;
                    confirm_action(&res)?;
                    return Ok(format!("{}: пауза", device.name));
                }
                Err("Пауза не поддерживается".into())
            }
            "dock" => {
                if let Some(a) = device.meta.get("dock").filter(|v| v.is_object()) {
                    let res = self.call(
                        region,
                        "/miotspec/action",
                        &json!({
                            "params": {
                                "did": did,
                                "siid": a["siid"].as_u64().unwrap_or(0),
                                "aiid": a["aiid"].as_u64().unwrap_or(0),
                                "in": []
                            }
                        }),
                    )?;
                    confirm_action(&res)?;
                    return Ok(format!("{}: возврат на базу", device.name));
                }
                Err("Возврат на базу не поддерживается".into())
            }
            "brightness" => {
                if let Some(p) = device.meta.get("brightness").filter(|v| v.is_object()) {
                    let v = value.as_u64().unwrap_or(50).clamp(1, 100);
                    let res = self.call(
                        region,
                        "/miotspec/prop/set",
                        &json!({
                            "params": [{
                                "did": did,
                                "siid": p["siid"].as_u64().unwrap_or(0),
                                "piid": p["piid"].as_u64().unwrap_or(0),
                                "value": v
                            }]
                        }),
                    )?;
                    confirm_set(&res)?;
                    return Ok(format!("{}: яркость {v}%", device.name));
                }
                Err("Яркость не поддерживается".into())
            }
            _ => Err(format!("Xiaomi: неизвестная команда «{cmd}»")),
        }
    }

    fn call(&self, region: &str, path: &str, payload: &Value) -> Result<Value, String> {
        let nonce = make_nonce()?;
        let signed = signed_nonce(&self.auth.ssecurity, &nonce)?;
        let data = serde_json::to_string(payload).map_err(|e| e.to_string())?;

        let mut fields = vec![("data".to_string(), data)];
        let sig1 = signature(path, &fields, &signed);
        fields.push(("rc4_hash__".to_string(), sig1));
        for (_, v) in &mut fields {
            *v = STANDARD.encode(rc4(&signed, v.as_bytes()));
        }
        let sig2 = signature(path, &fields, &signed);
        fields.push(("signature".to_string(), sig2));
        fields.push(("_nonce".to_string(), nonce));
        fields.push(("ssecurity".to_string(), self.auth.ssecurity.clone()));

        let form: String = fields
            .iter()
            .map(|(k, v)| format!("{}={}", url_encode(k), url_encode(v)))
            .collect::<Vec<_>>()
            .join("&");

        let host = if region.is_empty() || region == "cn" {
            "api.io.mi.com".to_string()
        } else {
            format!("{region}.api.io.mi.com")
        };
        let url = format!("https://{host}/app{path}");
        let cookie_user = if self.auth.cuser_id.is_empty() {
            format!("userId={}", self.auth.user_id)
        } else {
            format!("cUserId={}", self.auth.cuser_id)
        };
        let cookie = format!(
            "{cookie_user}; serviceToken={}; locale=ru_RU",
            self.auth.service_token
        );

        let resp = self.client.request(
            "POST",
            &url,
            &[
                ("Content-Type", "application/x-www-form-urlencoded"),
                ("User-Agent", "APP/com.xiaomi.mihome APPV/6.0.103"),
                ("x-xiaomi-protocal-flag-cli", "PROTOCAL-HTTP2"),
                ("MIOT-ENCRYPT-ALGORITHM", "ENCRYPT-RC4"),
                ("Cookie", cookie.as_str()),
            ],
            Some(form.as_bytes()),
            Duration::from_secs(12),
        )?;

        if resp.status == 401 || resp.status == 403 {
            return Err("Xiaomi не принял вход — переавторизуйтесь в YaJarvis".into());
        }
        let body_text = resp.text();
        let trimmed = body_text.trim();
        let decoded_bytes = STANDARD
            .decode(trimmed)
            .map(|enc| rc4(&signed, &enc))
            .unwrap_or_else(|_| trimmed.as_bytes().to_vec());
        let env: Value = serde_json::from_slice(&decoded_bytes)
            .map_err(|_| format!("Неверный ответ Xiaomi (HTTP {})", resp.status))?;

        let code = env.get("code").and_then(Value::as_i64).unwrap_or(-1);
        if code != 0 {
            let msg = env
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("ошибка Xiaomi");
            if matches!(code, 2 | 3) || msg.to_ascii_lowercase().contains("auth") {
                return Err("Xiaomi не принял вход — переавторизуйтесь в YaJarvis".into());
            }
            return Err(format!("Xiaomi ({code}): {msg}"));
        }
        Ok(env.get("result").cloned().unwrap_or(Value::Null))
    }
}

fn confirm_set(res: &Value) -> Result<(), String> {
    if let Some(arr) = res.as_array() {
        for item in arr {
            if let Some(code) = item.get("code").and_then(Value::as_i64) {
                if code != 0 && code != 1 {
                    return Err(format!("Xiaomi устройство отказало (код {code})"));
                }
            }
        }
        return Ok(());
    }
    confirm_action(res)
}

fn confirm_action(res: &Value) -> Result<(), String> {
    match res.get("code").and_then(Value::as_i64) {
        Some(0 | 1) | None => Ok(()),
        Some(n) => Err(format!("Xiaomi устройство отказало (код {n})")),
    }
}

fn make_nonce() -> Result<String, String> {
    let mut raw = [0u8; 12];
    SystemRandom::new()
        .fill(&mut raw[..8])
        .map_err(|_| "Ошибка генерации nonce")?;
    let mins = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
        / 60;
    raw[8..].copy_from_slice(&(mins as u32).to_be_bytes());
    Ok(STANDARD.encode(raw))
}

fn signed_nonce(ssecurity: &str, nonce: &str) -> Result<String, String> {
    let mut hasher = Sha256::new();
    hasher.update(
        STANDARD
            .decode(ssecurity)
            .map_err(|_| "Некорректный ключ Xiaomi ssecurity")?,
    );
    hasher.update(STANDARD.decode(nonce).map_err(|_| "Некорректный nonce")?);
    Ok(STANDARD.encode(hasher.finalize()))
}

fn signature(path: &str, fields: &[(String, String)], signed: &str) -> String {
    let mut parts = vec!["POST".to_string(), path.to_string()];
    for (k, v) in fields {
        parts.push(format!("{k}={v}"));
    }
    parts.push(signed.to_string());
    let mut h = sha1::Sha1::new();
    h.update(parts.join("&").as_bytes());
    STANDARD.encode(h.finalize())
}

fn rc4(key_b64: &str, data: &[u8]) -> Vec<u8> {
    let key = STANDARD.decode(key_b64).unwrap_or_default();
    if key.is_empty() {
        return data.to_vec();
    }
    let mut s = [0u8; 256];
    for (i, slot) in s.iter_mut().enumerate() {
        *slot = i as u8;
    }
    let mut j: u8 = 0;
    for i in 0..256 {
        j = j.wrapping_add(s[i]).wrapping_add(key[i % key.len()]);
        s.swap(i, j as usize);
    }
    let (mut i, mut j) = (0u8, 0u8);
    let mut next = || {
        i = i.wrapping_add(1);
        j = j.wrapping_add(s[i as usize]);
        s.swap(i as usize, j as usize);
        s[s[i as usize].wrapping_add(s[j as usize]) as usize]
    };
    for _ in 0..1024 {
        let _ = next();
    }
    data.iter().map(|b| b ^ next()).collect()
}

fn is_interesting_prop(name: &str) -> bool {
    let low = name.to_ascii_lowercase();
    low.ends_with(".on")
        || low.contains("brightness")
        || low.contains("temperature")
        || low.contains("humidity")
        || low.contains("battery-level")
        || low.contains("water-level")
        || low.contains("pm2.5")
        || low.contains("vacuum.status")
        || low.contains("connected-device-number")
}

fn find_power_prop(props: &[CachedProp]) -> Option<&CachedProp> {
    let preferred = [
        "light.on",
        "switch.on",
        "outlet.on",
        "humidifier.on",
        "air-purifier.on",
        "fan.on",
        "heater.on",
        "air-conditioner.on",
        "camera-control.on",
    ];
    for want in preferred {
        if let Some(p) = props.iter().find(|p| p.name == want && p.access.contains('w')) {
            return Some(p);
        }
    }
    props
        .iter()
        .find(|p| p.name.ends_with(".on") && p.format == "bool" && p.access.contains('w'))
}

fn find_prop<'a>(props: &'a [CachedProp], names: &[&str]) -> Option<&'a CachedProp> {
    for want in names {
        if let Some(p) = props
            .iter()
            .find(|p| (p.name == *want || p.name.ends_with(want)) && p.access.contains('w'))
        {
            return Some(p);
        }
    }
    None
}

fn find_action<'a>(actions: &'a [CachedAction], patterns: &[&str]) -> Option<&'a CachedAction> {
    for pat in patterns {
        if let Some(a) = actions
            .iter()
            .find(|a| a.name.to_ascii_lowercase().contains(pat) && a.r#in.is_empty())
        {
            return Some(a);
        }
    }
    None
}

fn infer_kind_from_model(spec_type: &str, model: &str) -> String {
    let s = format!("{} {}", spec_type, model).to_ascii_lowercase();
    if s.contains("vacuum") {
        "vacuum".into()
    } else if s.contains("humidifier") {
        "humidifier".into()
    } else if s.contains("airpurifier") || s.contains("air-purifier") {
        "air-purifier".into()
    } else if s.contains("light") || s.contains("yeelink") || s.contains("bulb") {
        "light".into()
    } else if s.contains("camera") {
        "camera".into()
    } else if s.contains("doorbell") || s.contains("cateye") {
        "video-doorbell".into()
    } else if s.contains("router") {
        "router".into()
    } else if s.contains("plug") || s.contains("socket") || s.contains("switch") {
        "socket".into()
    } else if s.contains("fitting") || s.contains("charger") || s.contains("cuk") {
        "fitting".into()
    } else {
        "other".into()
    }
}

fn map_xiaomi_kind(kind: &str, model: &str, name: &str) -> String {
    let k = kind.to_ascii_lowercase();
    let m = model.to_ascii_lowercase();
    let n = name.to_lowercase();
    if k.contains("vacuum") || m.contains("vacuum") {
        return "vacuum".into();
    }
    if k.contains("humidifier") || m.contains("humidifier") {
        return "humidifier".into();
    }
    if k.contains("purifier") || m.contains("purifier") {
        return "purifier".into();
    }
    if k.contains("light") || m.contains("light") || m.contains("yeelink") {
        if m.contains("ceil") || n.contains("потолоч") || n.contains("люстр") {
            return "chandelier".into();
        }
        return "light".into();
    }
    if k.contains("doorbell") || m.contains("cateye") || n.contains("звонок") {
        return "doorbell".into();
    }
    if k.contains("camera") || m.contains("camera") {
        return "camera".into();
    }
    if k.contains("router") || m.contains("router") {
        return "router".into();
    }
    if k.contains("fitting") || m.contains("cuk") || n.contains("charger") {
        return "charger".into();
    }
    if k.contains("plug") || k.contains("socket") || k.contains("switch") {
        return "socket".into();
    }
    if k.contains("curtain") {
        return "curtain".into();
    }
    if k.contains("sensor") {
        return "sensor".into();
    }
    "other".into()
}

fn as_u64(v: &Value) -> Option<u64> {
    v.as_u64().or_else(|| v.as_str()?.parse().ok())
}
