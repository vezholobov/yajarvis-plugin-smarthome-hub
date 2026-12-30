//! Home Assistant REST API: опционально подхватывается, если настроен в settings.json YaJarvis.

use crate::http_client::HttpClient;
use crate::model::{Device, Metric, Scenario};
use crate::secrets::HaAuth;
use serde_json::{json, Value};
use std::time::Duration;

pub struct HaProvider<'a> {
    auth: &'a HaAuth,
    client: &'a HttpClient,
}

impl<'a> HaProvider<'a> {
    pub fn new(auth: &'a HaAuth, client: &'a HttpClient) -> Self {
        Self { auth, client }
    }

    pub fn fetch(&self) -> Result<(Vec<Device>, Vec<Scenario>), String> {
        let url = format!("{}/api/states", self.auth.url);
        let bearer = format!("Bearer {}", self.auth.token);
        let resp = self.client.request(
            "GET",
            &url,
            &[("Authorization", bearer.as_str())],
            None,
            Duration::from_secs(10),
        )?;
        if resp.status == 401 || resp.status == 403 {
            return Err("Home Assistant не принял токен".into());
        }
        let states: Vec<Value> = serde_json::from_slice(&resp.body)
            .map_err(|_| format!("Home Assistant: неверный JSON (HTTP {})", resp.status))?;

        let mut devices = Vec::new();
        let mut scenarios = Vec::new();

        for item in states {
            let Some(entity_id) = item.get("entity_id").and_then(Value::as_str) else {
                continue;
            };
            let Some((domain, _)) = entity_id.split_once('.') else {
                continue;
            };
            let state_str = item.get("state").and_then(Value::as_str).unwrap_or("");
            let attrs = item.get("attributes").and_then(Value::as_object);
            let name = attrs
                .and_then(|a| a.get("friendly_name"))
                .and_then(Value::as_str)
                .unwrap_or(entity_id)
                .trim()
                .to_string();

            if matches!(domain, "scene" | "script") {
                scenarios.push(Scenario {
                    id: format!("ha:{entity_id}"),
                    provider: "homeassistant".into(),
                    provider_label: "HA".into(),
                    external_id: entity_id.to_string(),
                    name,
                    active: true,
                });
                continue;
            }

            let kind = match domain {
                "light" => "light",
                "switch" | "input_boolean" => "socket",
                "fan" => "purifier",
                "humidifier" => "humidifier",
                "vacuum" => "vacuum",
                "climate" => "thermostat",
                "cover" => "curtain",
                "media_player" => "tv",
                _ => continue,
            };

            let online = !matches!(state_str, "unavailable" | "unknown");
            let on = match domain {
                "vacuum" => Some(matches!(state_str, "cleaning" | "returning")),
                "climate" => Some(state_str != "off"),
                "cover" => Some(state_str == "open" || state_str == "opening"),
                _ => Some(state_str == "on" || state_str == "playing"),
            };

            let brightness = attrs
                .and_then(|a| a.get("brightness"))
                .and_then(Value::as_f64)
                .map(|b| ((b / 255.0) * 100.0).round().clamp(1.0, 100.0) as u32);
            let target_temp = attrs.and_then(|a| a.get("temperature")).and_then(Value::as_f64);
            let mut metrics = Vec::new();
            if let Some(cur) = attrs
                .and_then(|a| a.get("current_temperature"))
                .and_then(Value::as_f64)
            {
                metrics.push(Metric {
                    key: "temperature".into(),
                    label: "Температура".into(),
                    value: format!("{cur:.1}"),
                    unit: "°C".into(),
                    raw: Some(cur),
                });
            }
            if let Some(h) = attrs
                .and_then(|a| a.get("current_humidity"))
                .and_then(Value::as_f64)
            {
                metrics.push(Metric {
                    key: "humidity".into(),
                    label: "Влажность".into(),
                    value: format!("{:.0}", h.round()),
                    unit: "%".into(),
                    raw: Some(h),
                });
            }

            let mut dev = Device {
                id: format!("ha:{entity_id}"),
                provider: "homeassistant".into(),
                provider_label: "HA".into(),
                external_id: entity_id.to_string(),
                name,
                room: String::new(),
                kind: kind.into(),
                online,
                on,
                paused: Some(state_str == "paused"),
                controllable: true,
                can_toggle: true,
                can_pause: domain == "vacuum",
                can_dock: domain == "vacuum",
                brightness,
                temp_k: None,
                target_temp,
                temp_min: attrs.and_then(|a| a.get("min_temp")).and_then(Value::as_f64),
                temp_max: attrs.and_then(|a| a.get("max_temp")).and_then(Value::as_f64),
                temp_step: Some(0.5),
                mode_instance: None,
                mode: None,
                modes: Vec::new(),
                toggles: Vec::new(),
                metrics,
                subtitle: String::new(),
                linked_providers: Vec::new(),
                meta: json!({ "domain": domain }),
            };
            dev.rebuild_subtitle();
            devices.push(dev);
        }
        Ok((devices, scenarios))
    }

    pub fn control(&self, device: &Device, cmd: &str, value: &Value) -> Result<String, String> {
        let domain = device
            .meta
            .get("domain")
            .and_then(Value::as_str)
            .unwrap_or("homeassistant");
        let (svc_domain, service, payload) = match cmd {
            "power" => {
                let on = value
                    .as_bool()
                    .unwrap_or_else(|| !device.on.unwrap_or(false));
                let svc = if domain == "vacuum" {
                    if on { "start" } else { "stop" }
                } else if domain == "cover" {
                    if on { "open_cover" } else { "close_cover" }
                } else if on {
                    "turn_on"
                } else {
                    "turn_off"
                };
                (domain, svc, json!({ "entity_id": device.external_id }))
            }
            "pause" => (domain, "pause", json!({ "entity_id": device.external_id })),
            "dock" => (
                domain,
                "return_to_base",
                json!({ "entity_id": device.external_id }),
            ),
            "brightness" => {
                let pct = value.as_u64().unwrap_or(50).clamp(1, 100);
                (
                    "light",
                    "turn_on",
                    json!({ "entity_id": device.external_id, "brightness_pct": pct }),
                )
            }
            "target_temp" => {
                let t = value.as_f64().unwrap_or(22.0);
                (
                    "climate",
                    "set_temperature",
                    json!({ "entity_id": device.external_id, "temperature": t }),
                )
            }
            _ => return Err(format!("HA: неизвестная команда «{cmd}»")),
        };
        self.call_service(svc_domain, service, &payload)?;
        Ok(format!("{}: выполнено", device.name))
    }

    pub fn run_scenario(&self, scenario: &Scenario) -> Result<String, String> {
        let domain = scenario
            .external_id
            .split('.')
            .next()
            .unwrap_or("scene");
        self.call_service(domain, "turn_on", &json!({ "entity_id": scenario.external_id }))?;
        Ok(format!("Сценарий «{}» запущен", scenario.name))
    }

    fn call_service(&self, domain: &str, service: &str, payload: &Value) -> Result<(), String> {
        let url = format!("{}/api/services/{domain}/{service}", self.auth.url);
        let bearer = format!("Bearer {}", self.auth.token);
        let body = serde_json::to_vec(payload).map_err(|e| e.to_string())?;
        let resp = self.client.request(
            "POST",
            &url,
            &[
                ("Authorization", bearer.as_str()),
                ("Content-Type", "application/json"),
            ],
            Some(&body),
            Duration::from_secs(10),
        )?;
        if resp.status >= 400 {
            return Err(format!("Home Assistant: HTTP {}", resp.status));
        }
        Ok(())
    }
}
