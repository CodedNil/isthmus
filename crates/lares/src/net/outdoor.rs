//! Current weather and forecast for the coordinates used by the sun model.
use crate::render::{
    SunSettings,
    weather::{WeatherCondition, condition},
};
use jiff::civil::Date;
use serde::Deserialize;
use std::{array, sync::Arc, time::Duration};
use tokio::{sync::watch, time::sleep};
use tracing::debug;

#[derive(Deserialize)]
struct Response {
    current: Current,
    hourly: Hourly,
    daily: Daily,
}

#[derive(Deserialize)]
struct Current {
    weather_code: Option<u8>,
}

#[derive(Deserialize)]
struct Hourly {
    time: Vec<String>,
    weather_code: Vec<Option<u8>>,
    temperature_2m: Vec<Option<f32>>,
    is_day: Vec<Option<u8>>,
}

#[derive(Deserialize)]
struct Daily {
    time: Vec<String>,
    weather_code: Vec<Option<u8>>,
    temperature_2m_max: Vec<Option<f32>>,
    temperature_2m_min: Vec<Option<f32>>,
}

pub const TODAY_SLOTS: usize = 6;
pub const WEEK_SLOTS: usize = 7;

pub struct ForecastSlot {
    pub label: String,
    pub temperature: String,
    pub weather: WeatherCondition,
    pub daylight: f32,
}

pub struct Forecast {
    pub current: WeatherCondition,
    pub today: [ForecastSlot; TODAY_SLOTS],
    pub week: [ForecastSlot; WEEK_SLOTS],
}

fn degrees(temperature: Option<f32>) -> String {
    temperature.map_or_else(|| "—".into(), |value| format!("{value:.0}°"))
}

impl From<Response> for Forecast {
    fn from(response: Response) -> Self {
        let weekday = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
        let today = response.daily.time.first().map(String::as_str);
        Self {
            current: condition(response.current.weather_code.unwrap_or_default()),
            today: array::from_fn(|slot| {
                let label = format!("{:02}:00", slot * 4);
                let index = today.and_then(|day| {
                    response
                        .hourly
                        .time
                        .iter()
                        .position(|time| time.get(..10) == Some(day) && time.get(11..16) == Some(label.as_str()))
                });
                ForecastSlot {
                    label,
                    temperature: degrees(index.and_then(|i| response.hourly.temperature_2m.get(i).copied().flatten())),
                    weather: condition(
                        index.and_then(|i| response.hourly.weather_code.get(i).copied().flatten()).unwrap_or_default(),
                    ),
                    daylight: f32::from(
                        index.and_then(|i| response.hourly.is_day.get(i).copied().flatten()).unwrap_or(1),
                    ),
                }
            }),
            week: array::from_fn(|index| ForecastSlot {
                label: response
                    .daily
                    .time
                    .get(index)
                    .and_then(|date| date.parse::<Date>().ok())
                    .map_or_else(|| "—".into(), |day| weekday[day.weekday().to_monday_zero_offset() as usize].into()),
                temperature: format!(
                    "{}/{}",
                    degrees(response.daily.temperature_2m_max.get(index).copied().flatten()),
                    degrees(response.daily.temperature_2m_min.get(index).copied().flatten()),
                ),
                weather: condition(response.daily.weather_code.get(index).copied().flatten().unwrap_or_default()),
                daylight: 1.0,
            }),
        }
    }
}

pub fn subscribe(location: SunSettings) -> watch::Receiver<Option<Arc<Forecast>>> {
    let (latest, updates) = watch::channel(None);
    tokio::spawn(async move {
        let Ok(client) = reqwest::Client::builder().timeout(Duration::from_secs(12)).build() else { return };
        let url = format!(
            "https://api.open-meteo.com/v1/forecast?latitude={}&longitude={}&timezone=auto&forecast_days=7\
             &current=weather_code&hourly=weather_code,temperature_2m,is_day\
             &daily=weather_code,temperature_2m_max,temperature_2m_min",
            location.latitude, location.longitude
        );
        loop {
            let forecast = async { client.get(&url).send().await?.error_for_status()?.json::<Response>().await };
            let delay = tokio::select! {
                () = latest.closed() => break,
                result = forecast => match result {
                    Ok(response) => {
                        latest.send_replace(Some(Arc::new(Forecast::from(response))));
                        Duration::from_mins(15)
                    }
                    Err(error) => {
                        debug!(%error, "Could not refresh Lares weather");
                        Duration::from_mins(1)
                    }
                }
            };
            tokio::select! {
                () = latest.closed() => break,
                () = sleep(delay) => {}
            }
        }
    });
    updates
}
