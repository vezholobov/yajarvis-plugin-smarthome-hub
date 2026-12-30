//! Единая модель устройств, метрик, сценариев и статуса провайдеров.

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Metric {
    pub key: String,
    pub label: String,
    pub value: String,
    pub unit: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raw: Option<f64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DeviceToggle {
    pub instance: String,
    pub label: String,
    pub value: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Device {
    pub id: String,
    pub provider: String,
    pub provider_label: String,
    pub external_id: String,
    pub name: String,
    pub room: String,
    pub kind: String,
    pub online: bool,
    pub on: Option<bool>,
    pub paused: Option<bool>,
    pub controllable: bool,
    pub can_toggle: bool,
    pub can_pause: bool,
    pub can_dock: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub brightness: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temp_k: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_temp: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temp_min: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temp_max: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temp_step: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode_instance: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub modes: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub toggles: Vec<DeviceToggle>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub metrics: Vec<Metric>,
    pub subtitle: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub linked_providers: Vec<String>,
    /// Метаданные провайдера для управления (siid/piid/aiid, region — никогда не токены).
    #[serde(skip_serializing)]
    pub meta: Value,
}

impl Device {
    pub fn emoji(&self) -> &'static str {
        match self.kind.as_str() {
            "light" => "💡",
            "chandelier" => "✨",
            "strip" => "🎄",
            "vacuum" => "🤖",
            "humidifier" => "💧",
            "purifier" => "🌬️",
            "thermostat" => "🌡️",
            "tv" => "📺",
            "speaker" => "🔊",
            "meter_hot" => "🔥",
            "meter_cold" => "💧",
            "intercom" => "🚪",
            "camera" => "📷",
            "doorbell" => "🔔",
            "router" => "📡",
            "socket" | "switch" => "🔌",
            "charger" => "⚡",
            "curtain" => "🪟",
            "sensor" => "📟",
            _ => "🏠",
        }
    }

    pub fn is_meter(&self) -> bool {
        matches!(self.kind.as_str(), "meter_hot" | "meter_cold")
    }

    pub fn is_speaker(&self) -> bool {
        self.kind == "speaker"
    }

    pub fn rebuild_subtitle(&mut self) {
        if !self.online {
            self.subtitle = "Офлайн".into();
            return;
        }
        if self.is_meter() {
            if let Some(m) = self.metrics.first() {
                self.subtitle = format!("{} {}", m.value, m.unit).trim().to_string();
                return;
            }
        }
        let mut parts: Vec<String> = Vec::new();
        if self.kind == "thermostat" {
            if let Some(cur) = self.metrics.iter().find(|m| m.key == "temperature") {
                if let Some(tgt) = self.target_temp {
                    parts.push(format!("{}° → {}°", cur.value, fmt_temp(tgt)));
                } else {
                    parts.push(format!("{}°C", cur.value));
                }
            } else if let Some(tgt) = self.target_temp {
                parts.push(format!("Цель {}°C", fmt_temp(tgt)));
            }
        } else {
            if let Some(b) = self.brightness {
                if self.on == Some(true) {
                    parts.push(format!("Яркость {b}%"));
                }
            }
            for k in ["humidity", "temperature", "pm25", "battery", "water_level"] {
                if let Some(m) = self.metrics.iter().find(|m| m.key == k) {
                    if parts.len() < 2 {
                        let s = match k {
                            "pm25" => format!("PM2.5: {}", m.value),
                            "battery" => format!("🔋 {}%", m.value),
                            "water_level" => format!("Вода {}%", m.value),
                            "temperature" => format!("{}°", m.value),
                            "humidity" => format!("{}%", m.value),
                            _ => format!("{} {}", m.value, m.unit),
                        };
                        parts.push(s);
                    }
                }
            }
        }
        if parts.is_empty() {
            if self.paused == Some(true) {
                self.subtitle = "На паузе".into();
            } else if let Some(on) = self.on {
                self.subtitle = if on {
                    if self.kind == "vacuum" {
                        "Убирает".into()
                    } else {
                        "Включено".into()
                    }
                } else {
                    "Выключено".into()
                };
            } else {
                self.subtitle = "В сети".into();
            }
        } else {
            self.subtitle = parts.join(" · ");
        }
    }
}

pub fn fmt_temp(v: f64) -> String {
    if (v.fract()).abs() < 0.05 {
        format!("{v:.0}")
    } else {
        format!("{v:.1}")
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Scenario {
    pub id: String,
    pub provider: String,
    pub provider_label: String,
    pub external_id: String,
    pub name: String,
    pub active: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProviderStatus {
    pub id: String,
    pub name: String,
    pub connected: bool,
    pub device_count: usize,
    pub scenario_count: usize,
    pub error: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub source_label: String,
    #[serde(default)]
    pub plugin_installed: bool,
    #[serde(default)]
    pub plugin_enabled: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DisplayPrefs {
    pub deduplicate: bool,
    pub show_speakers: bool,
    pub show_offline: bool,
}

impl Default for DisplayPrefs {
    fn default() -> Self {
        Self {
            deduplicate: true,
            show_speakers: false,
            show_offline: true,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HubSnapshot {
    pub devices: Vec<Device>,
    pub scenarios: Vec<Scenario>,
    pub providers: Vec<ProviderStatus>,
    pub updated_at: u64,
    pub speaker_ip: String,
    pub jarvis_port: u16,
    #[serde(default)]
    pub jarvis_https: bool,
    pub ui_port: u16,
    pub prefs: DisplayPrefs,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ControlRequest {
    pub id: String,
    pub cmd: String,
    #[serde(default)]
    pub value: Value,
    #[serde(default)]
    pub instance: String,
}
