//! Floor-plan equipment readings and the entities used by the Home Assistant dashboard.
use serde::{Deserialize, Serialize};

pub const RECENT_POWER_MINUTES: usize = 60;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum Device {
    Washer,
    Dishwasher,
    AirFryer,
    Microwave,
    Kettle,
    Toaster,
    Monitor,
    Desktop,
    Server,
}

impl Device {
    pub const ALL: [Self; 9] = [
        Self::Washer,
        Self::Dishwasher,
        Self::AirFryer,
        Self::Microwave,
        Self::Kettle,
        Self::Toaster,
        Self::Monitor,
        Self::Desktop,
        Self::Server,
    ];
    pub const APPLIANCES: [Self; 3] = [Self::Washer, Self::Dishwasher, Self::AirFryer];
    pub const SMALL_APPLIANCES: [Self; 3] = [Self::Microwave, Self::Kettle, Self::Toaster];

    #[cfg(feature = "client")]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Washer => "Washer-dryer",
            Self::Dishwasher => "Dishwasher",
            Self::AirFryer => "Air fryer",
            Self::Microwave => "Microwave",
            Self::Kettle => "Kettle",
            Self::Toaster => "Toaster",
            Self::Monitor => "Monitor",
            Self::Desktop => "Desktop",
            Self::Server => "Server",
        }
    }

    #[cfg(feature = "server")]
    pub const fn power_entity(self) -> &'static str {
        match self {
            Self::Washer => "sensor.washer_dryer_power",
            Self::Dishwasher => "sensor.dishwasher_power_2",
            Self::AirFryer => "sensor.air_fryer_power",
            Self::Microwave => "sensor.microwave_power",
            Self::Kettle => "sensor.kettle_power",
            Self::Toaster => "sensor.toaster_power",
            Self::Monitor => "sensor.lounge_tv_power_2",
            Self::Desktop => "sensor.desktop_switch_device_power",
            Self::Server => "sensor.server_power",
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum Cycle {
    Running(String),
    Active,
    Finished(Option<String>),
    AirFryer(String),
}

#[cfg(any(feature = "client", test))]
impl Cycle {
    #[cfg(feature = "client")]
    pub fn finished(&self) -> bool {
        matches!(self, Self::Finished(_)) || matches!(self, Self::AirFryer(status) if status.starts_with('✓'))
    }

    #[cfg(feature = "client")]
    pub fn detail(&self) -> String {
        match self {
            Self::Running(elapsed) => format!("Running · {elapsed}"),
            Self::Active => "Running".into(),
            Self::Finished(Some(ago)) | Self::AirFryer(ago) if self.finished() => {
                let ago = ago.trim_start_matches("✓ ");
                if ago.ends_with(" ago") { format!("Finished {ago}") } else { ago.to_owned() }
            }
            Self::Finished(_) => "Finished".into(),
            Self::AirFryer(status) if status.ends_with(" W") => "Running".into(),
            Self::AirFryer(status) => format!("Running · {status}"),
        }
    }
}

/// Ordered as on the Home Assistant server detail panel. Boot time is carried separately.
pub const SERVER_METRICS: [(&str, &str, &str); 8] = [
    ("sensor.system_monitor_processor_use", "CPU", "%"),
    ("sensor.system_monitor_processor_temperature", "CPU temperature", "°C"),
    ("sensor.system_monitor_memory_usage", "RAM", "%"),
    ("sensor.system_monitor_load_5m", "Load (5 min)", ""),
    ("sensor.system_monitor_disk_usage_persistent", "System disk", "%"),
    ("sensor.system_monitor_disk_usage_mnt_storage", "Storage disk", "%"),
    ("sensor.system_monitor_network_throughput_in_enp3s0", "Network in", "MB/s"),
    ("sensor.system_monitor_network_throughput_out_enp3s0", "Network out", "MB/s"),
];

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct Equipment {
    pub power_present: [bool; Device::ALL.len()],
    pub watts: [Option<f32>; Device::ALL.len()],
    pub cycles: [Option<Cycle>; Device::APPLIANCES.len()],
    pub server_metrics: [Option<f32>; SERVER_METRICS.len()],
    pub server_boot: Option<i64>,
}

/// Average watts over equal slices of a window, oldest first, or `None` before the recorder answers.
pub type PowerSeries = Option<Vec<Option<f32>>>;

#[cfg(any(feature = "client", test))]
impl Equipment {
    #[cfg(feature = "client")]
    pub fn cycle(&self, device: Device) -> Option<&Cycle> {
        self.cycles.get(device as usize).and_then(Option::as_ref)
    }

    /// Small appliances only show wattage on the map while in use.
    pub fn visible(&self, device: Device) -> bool {
        !Device::SMALL_APPLIANCES.contains(&device) || self.watts[device as usize].is_some_and(|watts| watts > 3.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shows_charted_equipment_and_only_active_small_appliances() {
        let mut readings = Equipment::default();
        assert!(!readings.visible(Device::Kettle));
        readings.watts[Device::Kettle as usize] = Some(3.0);
        assert!(!readings.visible(Device::Kettle));
        readings.watts[Device::Kettle as usize] = Some(1234.0);
        assert!(readings.visible(Device::Kettle));
        assert!(readings.visible(Device::Desktop));
        assert!(readings.visible(Device::AirFryer));
    }
}
