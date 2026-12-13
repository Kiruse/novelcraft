use std::num::ParseIntError;

use anyhow::Context;
use chrono::{DateTime, Datelike, Days, NaiveTime, Timelike, Utc};
use kiruklaw_agent_loop::{AgentToolset, toolset};
use serde::{Deserialize, Serialize};

use crate::game::state::{GameState, GameStateView};
use crate::util::keypath::{KeypathPart, KeypathProvider};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "variant")]
pub enum TimeModule {
  Standard,
}

impl TimeModule {
  fn default_time(&self) -> Time {
    match self {
      Self::Standard => Time::standard((Utc::now().timestamp() / 60) as usize),
    }
  }

  pub async fn get(&self, state: &GameState) -> anyhow::Result<Time> {
    let Some(module) = state.get(Self::ID.into()) else {
      return Ok(self.default_time());
    };
    Ok(module.get(TimeKeypath::CurrentTime)
      .await
      .transpose()
      .context("Failed to restore world time")?
      .unwrap_or_else(|| self.default_time()))
  }
}

impl super::IGameplayModule for TimeModule {}

#[toolset(strip_suffix = "module")]
impl AgentToolset<GameStateView> for TimeModule {
  /// Advance the current time by the given amount of days/hours/minutes.
  /// Use days sparingly. Don't skip ahead eagerly, let the player choose.
  /// All arguments are cumulative. 2 hours + 90 minutes will advance by
  /// 3 hours, 30 minutes total.
  async fn advance_by(
    &self,
    state: GameStateView,
    days: Option<u32>,
    hours: Option<u32>,
    minutes: Option<u32>,
  ) -> anyhow::Result<String> {
    let days = days.unwrap_or_default();
    let hours = hours.unwrap_or_default();
    let minutes = minutes.unwrap_or_default();
    let total = days * 3600 + hours * 60 + minutes;

    if total == 0 {
      anyhow::bail!("No time given");
    }

    let keypath = TimeKeypath::CurrentTime;
    let current = state.get(Self::ID.into(), &keypath)
      .await
      .transpose()?
      .unwrap_or_else(|| self.default_time());
    let current = (current + Time::standard(total as usize))?;
    state.set(&keypath, &current).await?;
    Ok(format!("Time advanced to {current}"))
  }

  /// Advance to a specific time in format `HH:mm`. If the given time
  /// is in the past, advance to the next day. Don't skip ahead eagerly,
  /// let the player choose.
  async fn advance_to(
    &self,
    state: GameStateView,
    time: String,
  ) -> anyhow::Result<String> {
    let curr = self.get(&state).await?.advance_to(&time)?;
    state.set(TimeKeypath::CurrentTime, &curr).await?;
    Ok(format!("Time advanced to {curr}"))
  }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Time {
  /// Like a UNIX timestamp, except it only stores minutes.
  Standard {
    mins: usize,
  },
}

impl Time {
  pub fn standard(mins: usize) -> Self {
    Self::Standard { mins }
  }

  pub fn unit(&self) -> usize {
    match self {
      Self::Standard { mins } => *mins,
    }
  }

  pub fn advance_to(&self, time: &str) -> Result<Time, TimeError> {
    match self {
      Self::Standard { mins } => {
        let mut split = time.split(':');
        let Some(hour) = split.next() else { unreachable!() };
        let Some(minute) = split.next() else {
          return Err(TimeError::format("expected `HH:mm`"));
        };

        let hour: u32 = hour.parse()?;
        let minute: u32 = minute.parse()?;
        let naive = NaiveTime::from_hms_opt(hour, minute, 0)
          .ok_or("invalid hour and/or minute")?;

        let mut time = DateTime::<Utc>::from_timestamp_secs(*mins as i64 * 60)
          .ok_or("failed to recover world time")?;

        let tomorrow = time.hour() > hour;

        time = time.with_time(naive)
          .single()
          .ok_or("new time out of bounds")?;

        if tomorrow {
          time = time.checked_add_days(Days::new(1))
            .ok_or("new time out of bounds")?;
        }

        Ok(Self::standard((time.timestamp() / 60) as usize))
      }
    }
  }
}

impl std::fmt::Display for Time {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    match self {
      Self::Standard { mins } => {
        let time = DateTime::<Utc>::from_timestamp_secs(*mins as i64 * 60)
          .ok_or(std::fmt::Error)?;
        f.write_fmt(format_args!(
          "{}, {} {} {} {}:{}",
          time.weekday(),
          time.day(),
          month3(time.month()),
          time.year(),
          time.hour(),
          time.minute(),
        ))?;
        Ok(())
      }
    }
  }
}

impl std::ops::Add for Time {
  type Output = Result<Self, TimeError>;
  fn add(self, rhs: Self) -> Self::Output {
    match (&self, &rhs) {
      (Self::Standard { .. }, Self::Standard { .. }) =>
        Ok(Self::Standard {
          mins: self.unit() + rhs.unit(),
        }),
      // _ => Err(TimeError::TypeMismatch),
    }
  }
}

// TODO: add the remaining arithmetic ops

fn month3(month: u32) -> &'static str {
  match month {
     1 => "Jan",
     2 => "Feb",
     3 => "Mar",
     4 => "Apr",
     5 => "May",
     6 => "Jun",
     7 => "Jul",
     8 => "Aug",
     9 => "Sep",
    10 => "Oct",
    11 => "Nov",
    12 => "Dec",
    _  => "???",
  }
}

#[derive(Debug, thiserror::Error)]
pub enum TimeError {
  #[error("Can only calculate with two times of the same kind.")]
  TypeMismatch,

  #[error("Format error: {0}")]
  Format(String),

  #[error("Parse error: {0}")]
  Parse(String),

  #[error("{0}")]
  Generic(String),
}

impl TimeError {
  pub fn format(msg: impl Into<String>) -> Self {
    Self::Format(msg.into())
  }

  pub fn parse(msg: impl Into<String>) -> Self {
    Self::Parse(msg.into())
  }

  pub fn generic(msg: impl Into<String>) -> Self {
    Self::Generic(msg.into())
  }
}

impl From<ParseIntError> for TimeError {
  fn from(value: ParseIntError) -> Self {
    Self::Parse(format!("{value}"))
  }
}

impl From<String> for TimeError {
  fn from(value: String) -> Self {
    Self::Generic(value)
  }
}

impl<'a> From<&'a str> for TimeError {
  fn from(value: &'a str) -> Self {
    Self::generic(value)
  }
}

#[derive(Debug, Clone)]
pub enum TimeKeypath {
  CurrentTime,
}

impl KeypathProvider for TimeKeypath {
  fn keypath(&self) -> impl Iterator<Item = KeypathPart<'_>> {
    std::iter::once("current".into())
  }
}
