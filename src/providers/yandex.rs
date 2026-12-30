//! Яндекс Умный дом: устройства, комнаты, показания и сценарии через api.iot.yandex.net/v1.0.

use crate::http_client::HttpClient;
use crate::model::{Device, DeviceToggle, Metric, Scenario};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::time::Duration;

const BASE: &str = "https://api.iot.yandex.net/v1.0";

pub struct YandexProvider<'a> {
    token: &'a str,
    client: &'a HttpClient,
}

impl<'a> YandexProvider<'a> {
    pub fn new(token: &'a str, client: &'a HttpClient) -> Self {
        Self { token, client }
    }

    fn get(&self, path: &str) -> Result<Value, String> {
        let url = format!("{BASE}/{path}");
        let auth = format!("Bearer {}", self.token);
        let resp = self.client.request(
            "GET",
            &url,
            &[("Authorization", auth.as_str())],
            None,
            Duration::from_secs(15),
        )?;
        let text = resp.text();
        let value: Value = serde_json::from_str(&text).map_err(|_| {
            format!(
                "Яндекс вернул не-JSON (HTTP {}): {}",
                resp.status,
                truncate(&text, 120)
            )
        })?;
        if resp.status == 401 || resp.status == 403 {
            return Err("Токен Яндекс Умного дома не принят — обновите вход в YaJarvis".into());
        }
        if value.get("status").and_then(Value::as_str) == Some("error") {
            let msg = value
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("ошибка API");
            return Err(format!("Яндекс Умный дом: {msg}"));
        }
        if let Some(err) = value.get("error").and_then(Value::as_str) {
            return Err(format!("Яндекс Умный дом: {err}"));
        }
        Ok(value)
    }

    fn post(&self, path: &str, body: &Value) -> Result<Value, String> {
        let url = format!("{BASE}/{path}");
        let auth = format!("Bearer {}", self.token);
        let payload = serde_json::to_vec(body).map_err(|e| e.to_string())?;
        let resp = self.client.request(
            "POST",
            &url,
            &[
                ("Authorization", auth.as_str()),
                ("Content-Type", "application/json"),
            ],
            Some(&payload),
            Duration::from_secs(15),
        )?;
        let text = resp.text();
        if resp.status == 401 || resp.status == 403 {
            return Err("Токен Яндекс Умного дома не принят".into());
        }
        if text.trim().is_empty() {
            if resp.status >= 400 {
                return Err(format!("Яндекс Умный дом: HTTP {}", resp.status));
            }
            return Ok(Value::Null);
        }
        let val: Value = serde_json::from_str(&text)
            .map_err(|_| format!("Яндекс вернул не-JSON: {}", truncate(&text, 120)))?;
        if val.get("status").and_then(Value::as_str) == Some("error") {
            let msg = val
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("ошибка выполнения");
            return Err(format!("Яндекс: {msg}"));
        }
        // Проверяем action_result внутри ответа devices/actions
        if let Some(devs) = val.get("devices").and_then(Value::as_array) {
            for d in devs {
                if let Some(caps) = d.get("capabilities").and_then(Value::as_array) {
                    for c in caps {
                        if let Some(ar) = c.get("state").and_then(|s| s.get("action_result")) {
                            if ar.get("status").and_then(Value::as_str) == Some("ERROR") {
                                let code = ar
                                    .get("error_code")
                                    .and_then(Value::as_str)
                                    .unwrap_or("ERROR");
                                let emsg = ar
                                    .get("error_message")
                                    .and_then(Value::as_str)
                                    .unwrap_or("");
                                return Err(friendly_yandex_error(code, emsg));
                            }
                        }
                    }
                }
            }
        }
        Ok(val)
    }

    pub fn fetch(&self) -> Result<(Vec<Device>, Vec<Scenario>), String> {
        let info = self.get("user/info")?;
        let mut rooms = HashMap::new();
        if let Some(list) = info.get("rooms").and_then(Value::as_array) {
            for r in list {
                if let (Some(id), Some(name)) = (
                    r.get("id").and_then(Value::as_str),
                    r.get("name").and_then(Value::as_str),
                ) {
                    rooms.insert(id.to_string(), name.trim().to_string());
                }
            }
        }

        let mut devices = Vec::new();
        if let Some(list) = info.get("devices").and_then(Value::as_array) {
            for d in list {
                if let Some(dev) = self.device_from(d, &rooms) {
                    devices.push(dev);
                }
            }
        }

        let mut scenarios = Vec::new();
        if let Some(list) = info.get("scenarios").and_then(Value::as_array) {
            for s in list {
                let (Some(id), Some(name)) = (
                    s.get("id").and_then(Value::as_str),
                    s.get("name").and_then(Value::as_str),
                ) else {
                    continue;
                };
                scenarios.push(Scenario {
                    id: format!("yandex:{id}"),
                    provider: "yandex".into(),
                    provider_label: "Яндекс".into(),
                    external_id: id.to_string(),
                    name: name.to_string(),
                    active: s.get("is_active").and_then(Value::as_bool).unwrap_or(true),
                });
            }
        }
        Ok((devices, scenarios))
    }

    fn device_from(&self, d: &Value, rooms: &HashMap<String, String>) -> Option<Device> {
        let id = d.get("id")?.as_str()?.to_string();
        let name = d
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("Устройство")
            .trim()
            .to_string();
        let room = d
            .get("room")
            .and_then(Value::as_str)
            .and_then(|rid| rooms.get(rid))
            .cloned()
            .unwrap_or_default();
        let type_raw = d.get("type").and_then(Value::as_str).unwrap_or("");
        let kind = map_type(type_raw, &name);

        let online = match d.get("state").and_then(Value::as_str) {
            Some("offline") | Some("not_found") => false,
            _ => true,
        };

        let mut on = None;
        let mut paused = None;
        let mut can_toggle = false;
        let mut can_pause = false;
        let mut brightness = None;
        let mut temp_k = None;
        let mut target_temp = None;
        let mut temp_min = None;
        let mut temp_max = None;
        let mut temp_step = None;
        let mut mode_instance = None;
        let mut mode = None;
        let mut modes = Vec::new();
        let mut toggles = Vec::new();
        let mut metrics = Vec::new();

        if let Some(caps) = d.get("capabilities").and_then(Value::as_array) {
            for c in caps {
                let ctype = c.get("type").and_then(Value::as_str).unwrap_or("");
                let instance = c
                    .get("state")
                    .and_then(|s| s.get("instance"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .or_else(|| {
                        c.get("parameters")
                            .and_then(|p| p.get("instance"))
                            .and_then(Value::as_str)
                    })
                    .unwrap_or("");
                let value = c.get("state").and_then(|s| s.get("value"));
                match ctype {
                    "devices.capabilities.on_off" => {
                        can_toggle = true;
                        on = Some(value.and_then(Value::as_bool).unwrap_or(false));
                    }
                    "devices.capabilities.toggle" => {
                        let val = value.and_then(Value::as_bool).unwrap_or(false);
                        if instance == "pause" {
                            can_pause = true;
                            paused = Some(val);
                        }
                        if !instance.is_empty() {
                            toggles.push(DeviceToggle {
                                instance: instance.to_string(),
                                label: toggle_label(instance).to_string(),
                                value: val,
                            });
                        }
                    }
                    "devices.capabilities.range" => {
                        let range = c.get("parameters").and_then(|p| p.get("range"));
                        if instance == "brightness" {
                            brightness = value
                                .and_then(Value::as_f64)
                                .map(|v| v.round().clamp(0.0, 100.0) as u32)
                                .or(Some(100));
                        } else if instance == "temperature" {
                            target_temp = value.and_then(Value::as_f64);
                            temp_min = range
                                .and_then(|r| r.get("min"))
                                .and_then(Value::as_f64)
                                .or(Some(5.0));
                            temp_max = range
                                .and_then(|r| r.get("max"))
                                .and_then(Value::as_f64)
                                .or(Some(35.0));
                            temp_step = range
                                .and_then(|r| r.get("step"))
                                .and_then(Value::as_f64)
                                .or(Some(0.5));
                        }
                    }
                    "devices.capabilities.color_setting" => {
                        let has_tk = instance == "temperature_k"
                            || c.get("parameters")
                                .and_then(|p| p.get("temperature_k"))
                                .is_some();
                        if has_tk {
                            let val = if instance == "temperature_k" {
                                value.and_then(Value::as_f64).map(|v| v.round() as u32)
                            } else {
                                None
                            };
                            temp_k = val.or(Some(4000));
                        }
                    }
                    "devices.capabilities.mode" => {
                        // Выбираем основной рабочий режим (fan_speed, work_speed, thermostat, program...)
                        let priority = matches!(
                            instance,
                            "fan_speed" | "work_speed" | "thermostat" | "program" | "cleanup_mode"
                        );
                        if mode_instance.is_none() || priority {
                            mode_instance = Some(instance.to_string());
                            mode = value.and_then(Value::as_str).map(|s| s.to_string());
                            let raw_modes = c
                                .get("parameters")
                                .and_then(|p| p.get("modes").or_else(|| p.get("options")))
                                .and_then(Value::as_array);
                            if let Some(list) = raw_modes {
                                modes = list
                                    .iter()
                                    .filter_map(|o| o.get("value").and_then(Value::as_str))
                                    .map(|s| s.to_string())
                                    .collect();
                            }
                        }
                    }
                    _ => {}
                }
            }
        }

        if let Some(props) = d.get("properties").and_then(Value::as_array) {
            for p in props {
                let instance = p
                    .get("parameters")
                    .and_then(|x| x.get("instance"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .or_else(|| {
                        p.get("state")
                            .and_then(|s| s.get("instance"))
                            .and_then(Value::as_str)
                    })
                    .unwrap_or("");
                let value = p.get("state").and_then(|s| s.get("value"));
                let Some(val) = value else { continue };
                if val.is_null() {
                    continue;
                }
                let unit_raw = p
                    .get("parameters")
                    .and_then(|x| x.get("unit"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let (key, label, default_unit) = match instance {
                    "temperature" => ("temperature", "Температура", "°C"),
                    "humidity" => ("humidity", "Влажность", "%"),
                    "battery_level" => ("battery", "Заряд", "%"),
                    "pm2.5_density" | "pm2_5_density" => ("pm25", "PM2.5", "мкг/м³"),
                    "water_level" => ("water_level", "Вода", "%"),
                    "water_meter" => ("water_meter", "Показания", "м³"),
                    "gas_meter" => ("gas_meter", "Газ", "м³"),
                    "electricity_meter" => ("electric_meter", "Электричество", "кВт·ч"),
                    "illumination" => ("illumination", "Освещённость", "лк"),
                    "co2_level" => ("co2", "CO₂", "ppm"),
                    "pressure" => ("pressure", "Давление", "мм"),
                    "voltage" => ("voltage", "Напряжение", "В"),
                    "power" => ("power", "Мощность", "Вт"),
                    "amperage" => ("amperage", "Ток", "А"),
                    "open" => ("open", "Состояние", ""),
                    "water_leak" => ("water_leak", "Протечка", ""),
                    "motion" => ("motion", "Движение", ""),
                    "charging_status" => ("charging", "Зарядка", ""),
                    _ => continue,
                };
                let unit = format_unit(unit_raw, default_unit);
                let (raw, text) = match val {
                    Value::Number(n) => {
                        let f = n.as_f64();
                        let s = f.map(fmt_num).unwrap_or_else(|| n.to_string());
                        (f, s)
                    }
                    Value::String(s) => {
                        let translated = translate_event(s);
                        (s.parse::<f64>().ok(), translated.to_string())
                    }
                    Value::Bool(b) => (None, if *b { "Да" } else { "Нет" }.to_string()),
                    _ => continue,
                };
                if text.is_empty() {
                    continue;
                }
                metrics.push(Metric {
                    key: key.into(),
                    label: label.into(),
                    value: text,
                    unit,
                    raw,
                });
            }
        }

        let controllable = can_toggle
            || can_pause
            || brightness.is_some()
            || target_temp.is_some()
            || !modes.is_empty();

        let mut dev = Device {
            id: format!("yandex:{id}"),
            provider: "yandex".into(),
            provider_label: "Яндекс".into(),
            external_id: id,
            name,
            room,
            kind,
            online,
            on,
            paused,
            controllable,
            can_toggle,
            can_pause,
            can_dock: false,
            brightness,
            temp_k,
            target_temp,
            temp_min,
            temp_max,
            temp_step,
            mode_instance,
            mode,
            modes,
            toggles,
            metrics,
            subtitle: String::new(),
            linked_providers: Vec::new(),
            meta: Value::Null,
        };
        dev.rebuild_subtitle();
        Some(dev)
    }

    pub fn control(
        &self,
        device: &Device,
        cmd: &str,
        value: &Value,
        instance: &str,
    ) -> Result<String, String> {
        let ext = &device.external_id;
        match cmd {
            "power" => {
                let on = value
                    .as_bool()
                    .unwrap_or_else(|| !device.on.unwrap_or(false));
                let body = json!({
                    "devices": [{
                        "id": ext,
                        "actions": [{
                            "type": "devices.capabilities.on_off",
                            "state": { "instance": "on", "value": on }
                        }]
                    }]
                });
                self.post("devices/actions", &body)?;
                Ok(if on {
                    if device.kind == "vacuum" {
                        format!("{}: запущен", device.name)
                    } else {
                        format!("{}: включено", device.name)
                    }
                } else if device.kind == "vacuum" {
                    format!("{}: остановлен", device.name)
                } else {
                    format!("{}: выключено", device.name)
                })
            }
            "pause" => {
                let p = value
                    .as_bool()
                    .unwrap_or_else(|| !device.paused.unwrap_or(false));
                let body = json!({
                    "devices": [{
                        "id": ext,
                        "actions": [{
                            "type": "devices.capabilities.toggle",
                            "state": { "instance": "pause", "value": p }
                        }]
                    }]
                });
                self.post("devices/actions", &body)?;
                Ok(if p {
                    format!("{}: на паузе", device.name)
                } else {
                    format!("{}: продолжено", device.name)
                })
            }
            "toggle" => {
                let val = value.as_bool().unwrap_or(false);
                let inst = if instance.is_empty() { "pause" } else { instance };
                let body = json!({
                    "devices": [{
                        "id": ext,
                        "actions": [{
                            "type": "devices.capabilities.toggle",
                            "state": { "instance": inst, "value": val }
                        }]
                    }]
                });
                self.post("devices/actions", &body)?;
                Ok(format!(
                    "{}: {} {}",
                    device.name,
                    toggle_label(inst),
                    if val { "вкл" } else { "выкл" }
                ))
            }
            "brightness" => {
                let v = value.as_u64().unwrap_or(50).clamp(1, 100);
                let body = json!({
                    "devices": [{
                        "id": ext,
                        "actions": [{
                            "type": "devices.capabilities.range",
                            "state": { "instance": "brightness", "value": v }
                        }]
                    }]
                });
                self.post("devices/actions", &body)?;
                Ok(format!("{}: яркость {v}%", device.name))
            }
            "color_temp" => {
                let v = value.as_u64().unwrap_or(3000).clamp(1500, 9000);
                let body = json!({
                    "devices": [{
                        "id": ext,
                        "actions": [{
                            "type": "devices.capabilities.color_setting",
                            "state": { "instance": "temperature_k", "value": v }
                        }]
                    }]
                });
                self.post("devices/actions", &body)?;
                Ok(format!("{}: свет {v} K", device.name))
            }
            "target_temp" => {
                let v = value.as_f64().unwrap_or(22.0);
                let body = json!({
                    "devices": [{
                        "id": ext,
                        "actions": [{
                            "type": "devices.capabilities.range",
                            "state": { "instance": "temperature", "value": v }
                        }]
                    }]
                });
                self.post("devices/actions", &body)?;
                Ok(format!("{}: цель {}°C", device.name, fmt_num(v)))
            }
            "mode" => {
                let inst = device
                    .mode_instance
                    .clone()
                    .unwrap_or_else(|| "fan_speed".into());
                let v = value.as_str().unwrap_or("").to_string();
                if v.is_empty() {
                    return Err("Не указан режим".into());
                }
                let body = json!({
                    "devices": [{
                        "id": ext,
                        "actions": [{
                            "type": "devices.capabilities.mode",
                            "state": { "instance": inst, "value": v }
                        }]
                    }]
                });
                self.post("devices/actions", &body)?;
                Ok(format!("{}: режим {}", device.name, mode_label(&v)))
            }
            _ => Err(format!("Неизвестная команда «{cmd}»")),
        }
    }

    pub fn run_scenario(&self, scenario: &Scenario) -> Result<String, String> {
        self.post(
            &format!("scenarios/{}/actions", scenario.external_id),
            &json!({}),
        )?;
        Ok(format!("Сценарий «{}» запущен", scenario.name))
    }
}

fn map_type(t: &str, name: &str) -> String {
    let t = t.trim_start_matches("devices.types.");
    if t == "light.ceiling" {
        return "chandelier".into();
    }
    if t == "light.strip" {
        return "strip".into();
    }
    if t.starts_with("light") {
        let low = name.to_lowercase();
        if low.contains("люстр") {
            return "chandelier".into();
        }
        if low.contains("елк") || low.contains("ёлк") || low.contains("лент") || low.contains("гирлянд") {
            return "strip".into();
        }
        return "light".into();
    }
    if t.starts_with("vacuum") {
        return "vacuum".into();
    }
    if t.starts_with("humidifier") {
        return "humidifier".into();
    }
    if t.starts_with("purifier") || t.contains("air_purifier") || t.contains("air_cleaner") {
        return "purifier".into();
    }
    if t.starts_with("thermostat") || t.starts_with("climate") {
        return "thermostat".into();
    }
    if t.starts_with("media_device.tv") || t == "tv" {
        return "tv".into();
    }
    if t.starts_with("smart_speaker") || t.contains("speaker") {
        return "speaker".into();
    }
    if t == "smart_meter.hot_water" {
        return "meter_hot".into();
    }
    if t == "smart_meter.cold_water" {
        return "meter_cold".into();
    }
    if t.starts_with("smart_meter") {
        return "sensor".into();
    }
    if t.starts_with("openable.curtain") {
        return "curtain".into();
    }
    if t.starts_with("openable") {
        return "intercom".into();
    }
    if t.starts_with("camera") {
        return "camera".into();
    }
    if t.starts_with("socket") || t.starts_with("switch") {
        return "socket".into();
    }
    if t.starts_with("sensor") {
        return "sensor".into();
    }
    "other".into()
}

fn toggle_label(inst: &str) -> &'static str {
    match inst {
        "pause" => "Пауза",
        "backlight" => "Подсветка",
        "controls_locked" => "Защита от детей",
        "mute" => "Без звука",
        "ionization" => "Ионизация",
        "oscillation" => "Вращение",
        "keep_warm" => "Подогрев",
        _ => "Переключатель",
    }
}

pub fn mode_label(mode: &str) -> &str {
    match mode {
        "auto" => "Авто",
        "quiet" | "silent" => "Тихий",
        "low" | "min" => "Слабый",
        "normal" | "medium" => "Средний",
        "fast" | "high" | "max" => "Сильный",
        "turbo" => "Турбо",
        "eco" => "Эко",
        "night" => "Ночной",
        _ => mode,
    }
}

fn format_unit(raw: &str, fallback: &str) -> String {
    match raw {
        "unit.percent" => "%".into(),
        "unit.temperature.celsius" => "°C".into(),
        "unit.temperature.kelvin" => "K".into(),
        "unit.cubic_meter" => "м³".into(),
        "unit.density.mcg_m3" => "мкг/м³".into(),
        "unit.ppm" => "ppm".into(),
        "unit.illumination.lux" => "лк".into(),
        "unit.pressure.mmhg" => "мм".into(),
        "unit.pressure.bar" => "бар".into(),
        "unit.volt" => "В".into(),
        "unit.watt" => "Вт".into(),
        "unit.ampere" => "А".into(),
        "unit.kilowatt_hour" => "кВт·ч".into(),
        _ => fallback.into(),
    }
}

fn translate_event(s: &str) -> &str {
    match s {
        "charging" => "Заряжается",
        "discharging" => "От батареи",
        "full" => "Заряжен",
        "opened" => "Открыто",
        "closed" => "Закрыто",
        "dry" => "Сухо",
        "leak" => "Протечка!",
        "detected" => "Движение",
        "not_detected" => "Спокойно",
        _ => s,
    }
}

fn friendly_yandex_error(code: &str, msg: &str) -> String {
    match code {
        "DEVICE_UNREACHABLE" => "Устройство не в сети".into(),
        "DEVICE_BUSY" => "Устройство занято".into(),
        "DEVICE_OFF" => "Устройство выключено".into(),
        "INVALID_ACTION" => "Действие не поддерживается устройством".into(),
        "NOT_SUPPORTED_IN_CURRENT_MODE" => "Недоступно в текущем режиме".into(),
        _ if !msg.is_empty() => format!("Яндекс: {msg}"),
        _ => format!("Яндекс: ошибка {code}"),
    }
}

fn fmt_num(v: f64) -> String {
    if (v - v.round()).abs() < 0.005 {
        format!("{:.0}", v.round())
    } else if ((v * 10.0) - (v * 10.0).round()).abs() < 0.01 {
        format!("{:.1}", v)
    } else {
        format!("{:.2}", v)
    }
}

fn truncate(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}
