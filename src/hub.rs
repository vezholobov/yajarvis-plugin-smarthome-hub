//! Центральное хранилище состояния умного дома: опрос всех подключённых провайдеров,
//! дедупликация устройств, кэширование и отправка команд управления.

use crate::http_client::HttpClient;
use crate::model::{
    ControlRequest, Device, DisplayPrefs, HubSnapshot, ProviderStatus, Scenario,
};
use crate::providers::{homeassistant::HaProvider, xiaomi::XiaomiProvider, yandex::YandexProvider};
use crate::secrets::{detect_lan_ip, load_credentials, Credentials};
use serde_json::{Map, Value};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[derive(Clone, Debug)]
pub struct PluginConfig {
    pub ui_port: u16,
    pub refresh_sec: u64,
    pub prefs: DisplayPrefs,
}

impl Default for PluginConfig {
    fn default() -> Self {
        Self {
            ui_port: 8095,
            refresh_sec: 45,
            prefs: DisplayPrefs::default(),
        }
    }
}

impl PluginConfig {
    pub fn apply_settings(&mut self, settings: &Map<String, Value>) {
        if let Some(p) = settings.get("ui_port").and_then(Value::as_u64) {
            if p == 0 || (1024..=65535).contains(&p) {
                self.ui_port = p as u16;
            }
        }
        if let Some(r) = settings.get("refresh_sec").and_then(Value::as_u64) {
            self.refresh_sec = r.clamp(15, 600);
        }
        if let Some(b) = settings.get("deduplicate").and_then(Value::as_bool) {
            self.prefs.deduplicate = b;
        }
        if let Some(b) = settings.get("show_speakers").and_then(Value::as_bool) {
            self.prefs.show_speakers = b;
        }
        if let Some(b) = settings.get("show_offline").and_then(Value::as_bool) {
            self.prefs.show_offline = b;
        }
    }
}

struct InnerState {
    creds: Credentials,
    raw_devices: Vec<Device>,
    scenarios: Vec<Scenario>,
    providers: Vec<ProviderStatus>,
    updated_at: u64,
    speaker_ip: String,
    config: PluginConfig,
    /// Текущий фильтр комнаты в виджете на главной странице ("" = все комнаты).
    widget_room: String,
}

fn provider_status(
    creds: &Credentials,
    id: &str,
    name: &str,
    connected: bool,
    device_count: usize,
    scenario_count: usize,
    error: String,
) -> ProviderStatus {
    let src = creds.source_info(id);
    ProviderStatus {
        id: id.into(),
        name: name.into(),
        connected,
        device_count,
        scenario_count,
        error,
        source_label: src.format_source(name),
        plugin_installed: src.installed,
        plugin_enabled: src.enabled,
    }
}

fn initial_providers(creds: &Credentials) -> Vec<ProviderStatus> {
    let mut list = vec![
        provider_status(
            creds,
            "yandex",
            "Яндекс Умный дом",
            creds.yandex_token.is_some(),
            0,
            0,
            String::new(),
        ),
        provider_status(
            creds,
            "xiaomi",
            "Xiaomi Home",
            creds.xiaomi.is_some(),
            0,
            0,
            String::new(),
        ),
        provider_status(
            creds,
            "homeassistant",
            "Home Assistant",
            creds.home_assistant.is_some(),
            0,
            0,
            String::new(),
        ),
        provider_status(
            creds,
            "smartlife",
            "Smart Life / Tuya",
            creds.tuya_connected,
            0,
            0,
            String::new(),
        ),
    ];
    if creds.zigbee_device_count > 0 {
        list.push(ProviderStatus {
            id: "zigbee".into(),
            name: "Zigbee (YaJarvis)".into(),
            connected: true,
            device_count: creds.zigbee_device_count,
            scenario_count: 0,
            error: String::new(),
            source_label: "Встроенный модуль Zigbee".into(),
            plugin_installed: true,
            plugin_enabled: true,
        });
    }
    list
}

pub struct Hub {
    client: Arc<HttpClient>,
    state: RwLock<InnerState>,
}

impl Hub {
    pub fn new(config: PluginConfig) -> Arc<Self> {
        let creds = load_credentials();
        let speaker_ip = detect_lan_ip();
        let providers = initial_providers(&creds);
        Arc::new(Self {
            client: Arc::new(HttpClient::new()),
            state: RwLock::new(InnerState {
                creds,
                raw_devices: Vec::new(),
                scenarios: Vec::new(),
                providers,
                updated_at: 0,
                speaker_ip,
                config,
                widget_room: String::new(),
            }),
        })
    }

    #[cfg(test)]
    pub fn from_test_snapshot(snap: HubSnapshot) -> Arc<Self> {
        let mut creds = Credentials::default();
        creds.jarvis_port = snap.jarvis_port;
        creds.jarvis_https = snap.jarvis_https;
        let cfg = PluginConfig {
            ui_port: snap.ui_port,
            refresh_sec: 45,
            prefs: snap.prefs.clone(),
        };
        Arc::new(Self {
            client: Arc::new(HttpClient::new()),
            state: RwLock::new(InnerState {
                creds,
                raw_devices: snap.devices,
                scenarios: snap.scenarios,
                providers: snap.providers,
                updated_at: snap.updated_at,
                speaker_ip: snap.speaker_ip,
                config: cfg,
                widget_room: String::new(),
            }),
        })
    }

    pub fn config(&self) -> PluginConfig {
        self.state.read().unwrap().config.clone()
    }

    pub fn update_settings(&self, settings: &Map<String, Value>) {
        let mut st = self.state.write().unwrap();
        st.config.apply_settings(settings);
    }

    pub fn update_prefs(&self, prefs: DisplayPrefs) {
        let mut st = self.state.write().unwrap();
        st.config.prefs = prefs;
    }

    pub fn set_widget_room(&self, room: String) {
        let mut st = self.state.write().unwrap();
        st.widget_room = room;
    }

    pub fn widget_room(&self) -> String {
        self.state.read().unwrap().widget_room.clone()
    }

    pub fn ui_url(&self) -> Option<String> {
        let st = self.state.read().unwrap();
        if st.config.ui_port == 0 {
            return None;
        }
        Some(format!("http://{}:{}", st.speaker_ip, st.config.ui_port))
    }

    pub fn ui_url_for_port(&self, port: u16) -> Option<String> {
        if port == 0 {
            return None;
        }
        let st = self.state.read().unwrap();
        Some(format!("http://{}:{port}", st.speaker_ip))
    }

    /// Дождаться завершения первичного фонового опроса (не дольше `max_wait`),
    /// чтобы открытие страницы сразу после старта демона показывало реальные счётчики.
    pub fn wait_initial_ready(&self, max_wait: Duration) {
        let start = Instant::now();
        while start.elapsed() < max_wait {
            if self.state.read().unwrap().updated_at > 0 {
                return;
            }
            std::thread::sleep(Duration::from_millis(80));
        }
    }

    /// Полное обновление всех подключённых провайдеров (параллельно в отдельных потоках).
    pub fn refresh_all(&self) -> HubSnapshot {
        let creds = load_credentials();
        let speaker_ip = detect_lan_ip();

        let yandex_tok = creds.yandex_token.clone();
        let ya_src = creds.source_info("yandex");
        let c_ya = self.client.clone();
        let h_ya = std::thread::spawn(move || -> (ProviderStatus, Vec<Device>, Vec<Scenario>) {
            let source_label = ya_src.format_source("Яндекс Умный дом");
            let Some(tok) = yandex_tok else {
                return (
                    ProviderStatus {
                        id: "yandex".into(),
                        name: "Яндекс Умный дом".into(),
                        connected: false,
                        device_count: 0,
                        scenario_count: 0,
                        error: String::new(),
                        source_label,
                        plugin_installed: ya_src.installed,
                        plugin_enabled: ya_src.enabled,
                    },
                    Vec::new(),
                    Vec::new(),
                );
            };
            let prov = YandexProvider::new(&tok, &c_ya);
            match prov.fetch() {
                Ok((devs, scens)) => (
                    ProviderStatus {
                        id: "yandex".into(),
                        name: "Яндекс Умный дом".into(),
                        connected: true,
                        device_count: devs.len(),
                        scenario_count: scens.len(),
                        error: String::new(),
                        source_label,
                        plugin_installed: ya_src.installed,
                        plugin_enabled: ya_src.enabled,
                    },
                    devs,
                    scens,
                ),
                Err(e) => (
                    ProviderStatus {
                        id: "yandex".into(),
                        name: "Яндекс Умный дом".into(),
                        connected: true,
                        device_count: 0,
                        scenario_count: 0,
                        error: e,
                        source_label,
                        plugin_installed: ya_src.installed,
                        plugin_enabled: ya_src.enabled,
                    },
                    Vec::new(),
                    Vec::new(),
                ),
            }
        });

        let xiaomi_auth = creds.xiaomi.clone();
        let mi_src = creds.source_info("xiaomi");
        let jarvis_dir = creds.jarvis_dir.clone();
        let c_mi = self.client.clone();
        let h_mi = std::thread::spawn(move || -> (ProviderStatus, Vec<Device>) {
            let source_label = mi_src.format_source("Xiaomi Home");
            let Some(auth) = xiaomi_auth else {
                return (
                    ProviderStatus {
                        id: "xiaomi".into(),
                        name: "Xiaomi Home".into(),
                        connected: false,
                        device_count: 0,
                        scenario_count: 0,
                        error: String::new(),
                        source_label,
                        plugin_installed: mi_src.installed,
                        plugin_enabled: mi_src.enabled,
                    },
                    Vec::new(),
                );
            };
            let prov = XiaomiProvider::new(&auth, &jarvis_dir, &c_mi);
            match prov.fetch() {
                Ok(devs) => (
                    ProviderStatus {
                        id: "xiaomi".into(),
                        name: "Xiaomi Home".into(),
                        connected: true,
                        device_count: devs.len(),
                        scenario_count: 0,
                        error: String::new(),
                        source_label,
                        plugin_installed: mi_src.installed,
                        plugin_enabled: mi_src.enabled,
                    },
                    devs,
                ),
                Err(e) => (
                    ProviderStatus {
                        id: "xiaomi".into(),
                        name: "Xiaomi Home".into(),
                        connected: true,
                        device_count: 0,
                        scenario_count: 0,
                        error: e,
                        source_label,
                        plugin_installed: mi_src.installed,
                        plugin_enabled: mi_src.enabled,
                    },
                    Vec::new(),
                ),
            }
        });

        let ha_auth = creds.home_assistant.clone();
        let ha_src = creds.source_info("homeassistant");
        let c_ha = self.client.clone();
        let h_ha = std::thread::spawn(move || -> (ProviderStatus, Vec<Device>, Vec<Scenario>) {
            let source_label = ha_src.format_source("Home Assistant");
            let Some(auth) = ha_auth else {
                return (
                    ProviderStatus {
                        id: "homeassistant".into(),
                        name: "Home Assistant".into(),
                        connected: false,
                        device_count: 0,
                        scenario_count: 0,
                        error: String::new(),
                        source_label,
                        plugin_installed: ha_src.installed,
                        plugin_enabled: ha_src.enabled,
                    },
                    Vec::new(),
                    Vec::new(),
                );
            };
            let prov = HaProvider::new(&auth, &c_ha);
            match prov.fetch() {
                Ok((devs, scens)) => (
                    ProviderStatus {
                        id: "homeassistant".into(),
                        name: "Home Assistant".into(),
                        connected: true,
                        device_count: devs.len(),
                        scenario_count: scens.len(),
                        error: String::new(),
                        source_label,
                        plugin_installed: ha_src.installed,
                        plugin_enabled: ha_src.enabled,
                    },
                    devs,
                    scens,
                ),
                Err(e) => (
                    ProviderStatus {
                        id: "homeassistant".into(),
                        name: "Home Assistant".into(),
                        connected: true,
                        device_count: 0,
                        scenario_count: 0,
                        error: e,
                        source_label,
                        plugin_installed: ha_src.installed,
                        plugin_enabled: ha_src.enabled,
                    },
                    Vec::new(),
                    Vec::new(),
                ),
            }
        });

        let (mut ya_st, mut ya_devs, ya_scens) = h_ya.join().unwrap_or_else(|_| {
            (
                provider_status(
                    &creds,
                    "yandex",
                    "Яндекс Умный дом",
                    creds.yandex_token.is_some(),
                    0,
                    0,
                    "сбой потока".into(),
                ),
                Vec::new(),
                Vec::new(),
            )
        });
        let (mut mi_st, mut mi_devs) = h_mi.join().unwrap_or_else(|_| {
            (
                provider_status(
                    &creds,
                    "xiaomi",
                    "Xiaomi Home",
                    creds.xiaomi.is_some(),
                    0,
                    0,
                    "сбой потока".into(),
                ),
                Vec::new(),
            )
        });
        let (mut ha_st, mut ha_devs, ha_scens) = h_ha.join().unwrap_or_else(|_| {
            (
                provider_status(
                    &creds,
                    "homeassistant",
                    "Home Assistant",
                    creds.home_assistant.is_some(),
                    0,
                    0,
                    "сбой потока".into(),
                ),
                Vec::new(),
                Vec::new(),
            )
        });

        let tuya_st = provider_status(
            &creds,
            "smartlife",
            "Smart Life / Tuya",
            creds.tuya_connected,
            0,
            0,
            String::new(),
        );

        let now = unix_now();
        {
            let mut st = self.state.write().unwrap();

            // Если один из провайдеров временно дал ошибку, сохраняем его последний удачный кэш устройств
            if !ya_st.error.is_empty() && ya_devs.is_empty() {
                let prev: Vec<Device> = st
                    .raw_devices
                    .iter()
                    .filter(|d| d.provider == "yandex")
                    .cloned()
                    .collect();
                if !prev.is_empty() {
                    ya_st.device_count = prev.len();
                    ya_devs = prev;
                }
            }
            if !mi_st.error.is_empty() && mi_devs.is_empty() {
                let prev: Vec<Device> = st
                    .raw_devices
                    .iter()
                    .filter(|d| d.provider == "xiaomi")
                    .cloned()
                    .collect();
                if !prev.is_empty() {
                    mi_st.device_count = prev.len();
                    mi_devs = prev;
                }
            }
            if !ha_st.error.is_empty() && ha_devs.is_empty() {
                let prev: Vec<Device> = st
                    .raw_devices
                    .iter()
                    .filter(|d| d.provider == "homeassistant")
                    .cloned()
                    .collect();
                if !prev.is_empty() {
                    ha_st.device_count = prev.len();
                    ha_devs = prev;
                }
            }

            let mut all_devices = Vec::new();
            all_devices.extend(ya_devs);
            all_devices.extend(mi_devs);
            all_devices.extend(ha_devs);

            let mut all_scenarios = Vec::new();
            all_scenarios.extend(ya_scens);
            all_scenarios.extend(ha_scens);

            let mut providers = vec![ya_st, mi_st, ha_st, tuya_st];
            if creds.zigbee_device_count > 0 {
                providers.push(ProviderStatus {
                    id: "zigbee".into(),
                    name: "Zigbee (YaJarvis)".into(),
                    connected: true,
                    device_count: creds.zigbee_device_count,
                    scenario_count: 0,
                    error: String::new(),
                    source_label: "Встроенный модуль Zigbee".into(),
                    plugin_installed: true,
                    plugin_enabled: true,
                });
            }

            st.raw_devices = all_devices;
            if !all_scenarios.is_empty() || st.scenarios.is_empty() {
                st.scenarios = all_scenarios;
            }
            st.creds = creds;
            st.providers = providers;
            st.updated_at = now;
            st.speaker_ip = speaker_ip;
        }
        self.snapshot()
    }

    pub fn snapshot(&self) -> HubSnapshot {
        let st = self.state.read().unwrap();
        let devices = build_device_view(&st.raw_devices, &st.config.prefs);
        HubSnapshot {
            devices,
            scenarios: st.scenarios.clone(),
            providers: st.providers.clone(),
            updated_at: st.updated_at,
            speaker_ip: st.speaker_ip.clone(),
            jarvis_port: st.creds.jarvis_port,
            jarvis_https: st.creds.jarvis_https,
            ui_port: st.config.ui_port,
            prefs: st.config.prefs.clone(),
        }
    }

    #[allow(dead_code)]
    pub fn find_device(&self, id: &str) -> Option<Device> {
        let st = self.state.read().unwrap();
        st.raw_devices.iter().find(|d| d.id == id).cloned()
    }

    pub fn control(&self, req: &ControlRequest) -> Result<(String, Option<Device>), String> {
        let (device, creds) = {
            let st = self.state.read().unwrap();
            let dev = st
                .raw_devices
                .iter()
                .find(|d| d.id == req.id)
                .cloned()
                .ok_or_else(|| "Устройство не найдено".to_string())?;
            (dev, st.creds.clone())
        };

        let msg = match device.provider.as_str() {
            "yandex" => {
                let tok = creds
                    .yandex_token
                    .as_deref()
                    .ok_or("Яндекс Умный дом не подключён")?;
                let prov = YandexProvider::new(tok, &self.client);
                prov.control(&device, &req.cmd, &req.value, &req.instance)?
            }
            "xiaomi" => {
                let auth = creds.xiaomi.as_ref().ok_or("Xiaomi Home не подключён")?;
                let prov = XiaomiProvider::new(auth, &creds.jarvis_dir, &self.client);
                prov.control(&device, &req.cmd, &req.value)?
            }
            "homeassistant" => {
                let auth = creds
                    .home_assistant
                    .as_ref()
                    .ok_or("Home Assistant не подключён")?;
                let prov = HaProvider::new(auth, &self.client);
                prov.control(&device, &req.cmd, &req.value)?
            }
            other => return Err(format!("Неизвестный провайдер «{other}»")),
        };

        // Оптимистично обновляем локальное состояние устройства сразу после успешной команды
        let updated = {
            let mut st = self.state.write().unwrap();
            if let Some(d) = st.raw_devices.iter_mut().find(|d| d.id == req.id) {
                match req.cmd.as_str() {
                    "power" => {
                        let next = req
                            .value
                            .as_bool()
                            .unwrap_or_else(|| !d.on.unwrap_or(false));
                        d.on = Some(next);
                        if !next && d.paused.is_some() {
                            d.paused = Some(false);
                        }
                    }
                    "pause" => {
                        let next = req
                            .value
                            .as_bool()
                            .unwrap_or_else(|| !d.paused.unwrap_or(false));
                        d.paused = Some(next);
                    }
                    "toggle" => {
                        let val = req.value.as_bool().unwrap_or(false);
                        if let Some(t) = d.toggles.iter_mut().find(|t| t.instance == req.instance) {
                            t.value = val;
                        }
                        if req.instance == "pause" {
                            d.paused = Some(val);
                        }
                    }
                    "brightness" => {
                        if let Some(v) = req.value.as_u64() {
                            d.brightness = Some(v.clamp(1, 100) as u32);
                            d.on = Some(true);
                        }
                    }
                    "color_temp" => {
                        if let Some(v) = req.value.as_u64() {
                            d.temp_k = Some(v as u32);
                        }
                    }
                    "target_temp" => {
                        if let Some(v) = req.value.as_f64() {
                            d.target_temp = Some(v);
                        }
                    }
                    "mode" => {
                        if let Some(v) = req.value.as_str() {
                            d.mode = Some(v.to_string());
                        }
                    }
                    _ => {}
                }
                d.rebuild_subtitle();
                Some(d.clone())
            } else {
                None
            }
        };

        Ok((msg, updated))
    }

    pub fn run_scenario(&self, scenario_id: &str) -> Result<String, String> {
        let (scenario, creds) = {
            let st = self.state.read().unwrap();
            let s = st
                .scenarios
                .iter()
                .find(|s| s.id == scenario_id)
                .cloned()
                .ok_or_else(|| "Сценарий не найден".to_string())?;
            (s, st.creds.clone())
        };
        match scenario.provider.as_str() {
            "yandex" => {
                let tok = creds
                    .yandex_token
                    .as_deref()
                    .ok_or("Яндекс Умный дом не подключён")?;
                let prov = YandexProvider::new(tok, &self.client);
                prov.run_scenario(&scenario)
            }
            "homeassistant" => {
                let auth = creds
                    .home_assistant
                    .as_ref()
                    .ok_or("Home Assistant не подключён")?;
                let prov = HaProvider::new(auth, &self.client);
                prov.run_scenario(&scenario)
            }
            other => Err(format!("Сценарии для «{other}» не поддерживаются")),
        }
    }
}

/// Фильтрация, дедупликация (Яндекс + Xiaomi) и сортировка устройств.
fn build_device_view(raw: &[Device], prefs: &DisplayPrefs) -> Vec<Device> {
    let mut primary: Vec<Device> = Vec::new();
    let mut secondary: Vec<Device> = Vec::new();

    for d in raw {
        if d.provider == "yandex" {
            primary.push(d.clone());
        } else {
            secondary.push(d.clone());
        }
    }

    if prefs.deduplicate {
        let mut kept_secondary = Vec::new();
        for sec in secondary {
            if let Some(idx) = find_duplicate_idx(&primary, &sec) {
                let target = &mut primary[idx];
                if !target.linked_providers.contains(&sec.provider_label) {
                    target.linked_providers.push(sec.provider_label.clone());
                }
                // Если Xiaomi точно знает что устройство офлайн и в Яндексе оно не включено
                if !sec.online
                    && target.on != Some(true)
                    && (target.kind == "vacuum" || target.metrics.is_empty())
                {
                    target.online = false;
                    target.rebuild_subtitle();
                }
                // Дополняем недостающие метрики из Xiaomi
                for m in &sec.metrics {
                    if !target.metrics.iter().any(|x| x.key == m.key) {
                        target.metrics.push(m.clone());
                    }
                }
                target.rebuild_subtitle();
            } else {
                kept_secondary.push(sec);
            }
        }
        primary.extend(kept_secondary);
    } else {
        primary.extend(secondary);
    }

    primary.retain(|d| {
        if !prefs.show_speakers && d.is_speaker() {
            return false;
        }
        if !prefs.show_offline && !d.online {
            return false;
        }
        true
    });

    primary.sort_by(|a, b| {
        (
            room_rank(&a.room),
            a.room.to_lowercase(),
            kind_rank(&a.kind),
            a.name.to_lowercase(),
        )
            .cmp(&(
                room_rank(&b.room),
                b.room.to_lowercase(),
                kind_rank(&b.kind),
                b.name.to_lowercase(),
            ))
    });
    primary
}

fn find_duplicate_idx(primary: &[Device], sec: &Device) -> Option<usize> {
    let sec_name = norm_str(&sec.name);
    let sec_room = norm_room(&sec.room);

    // 1. Точное или близкое совпадение названия (и комнаты, если заданы)
    for (i, p) in primary.iter().enumerate() {
        let p_name = norm_str(&p.name);
        let p_room = norm_room(&p.room);
        let same_room = p_room.is_empty() || sec_room.is_empty() || p_room == sec_room;
        if !same_room {
            continue;
        }
        if p_name == sec_name
            || (p_name.len() >= 5 && sec_name.contains(&p_name))
            || (sec_name.len() >= 5 && p_name.contains(&sec_name))
        {
            return Some(i);
        }
    }

    // 2. Один и тот же редкий тип устройства в одной и той же комнате (например, увлажнитель / очиститель)
    if !sec_room.is_empty() && matches!(sec.kind.as_str(), "humidifier" | "purifier") {
        let matches: Vec<usize> = primary
            .iter()
            .enumerate()
            .filter(|(_, p)| p.kind == sec.kind && norm_room(&p.room) == sec_room)
            .map(|(i, _)| i)
            .collect();
        if matches.len() == 1 {
            return Some(matches[0]);
        }
    }

    // 3. Роботы-пылесосы в одной комнате: сопоставляем по подстроке mi/roborock vs s10+/пылесос
    if sec.kind == "vacuum" && !sec_room.is_empty() {
        let sec_low = sec.name.to_lowercase();
        let is_mi_old = sec_low == "робот-пылесос" || sec_low.contains("m1s");
        for (i, p) in primary.iter().enumerate() {
            if p.kind != "vacuum" || norm_room(&p.room) != sec_room {
                continue;
            }
            let p_low = p.name.to_lowercase();
            if is_mi_old && p_low.contains("mi robot") {
                return Some(i);
            }
            if !is_mi_old && sec_low.contains("s10") && p_low == "пылесос" {
                return Some(i);
            }
        }
    }

    None
}

fn norm_str(s: &str) -> String {
    s.to_lowercase()
        .replace('ё', "е")
        .chars()
        .filter(|c| c.is_alphanumeric() || c.is_whitespace())
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn norm_room(s: &str) -> String {
    let n = norm_str(s);
    if n.starts_with("ванн") {
        "ванная".into()
    } else {
        n
    }
}

fn room_rank(room: &str) -> u8 {
    let r = room.to_lowercase();
    if r.contains("гостин") {
        1
    } else if r.contains("кухн") {
        2
    } else if r.contains("детск") {
        3
    } else if r.contains("спальн") {
        4
    } else if r.contains("кабинет") {
        5
    } else if r.contains("ванн") {
        6
    } else if r.contains("прихож") {
        7
    } else if r.is_empty() {
        99
    } else {
        50
    }
}

fn kind_rank(kind: &str) -> u8 {
    match kind {
        "light" | "chandelier" | "strip" => 1,
        "vacuum" => 2,
        "humidifier" | "purifier" => 3,
        "thermostat" => 4,
        "tv" => 5,
        "socket" | "switch" | "charger" => 6,
        "intercom" | "doorbell" | "camera" => 7,
        "meter_hot" | "meter_cold" => 8,
        "router" | "sensor" => 9,
        "speaker" => 10,
        _ => 20,
    }
}

pub fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// Детерминированный короткий идентификатор (8 hex символов) для action ID в виджете YaJarvis.
pub fn short_hash(s: &str) -> String {
    let mut h: u32 = 2166136261;
    for b in s.as_bytes() {
        h ^= *b as u32;
        h = h.wrapping_mul(16777619);
    }
    format!("{h:08x}")
}
