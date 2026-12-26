//! Automatic downloads from the SD card: what the owner wants, and when it last ran.

use crate::sdcard::{Card, Place};
use anyhow::{bail, Result};
use chrono::{DateTime, Days, Local, NaiveDate};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Plan {
    pub on: bool,
    /// How many days to look at, today included.
    pub days: u32,
    pub every_hours: u32,
    /// Only recordings that start between these times, in minutes after midnight. The same twice means all day.
    pub from: u32,
    pub to: u32,
}

impl Default for Plan {
    fn default() -> Self {
        Self { on: false, days: 2, every_hours: 6, from: 0, to: 0 }
    }
}

impl Plan {
    fn check(&self) -> Result<()> {
        if !(1..=31).contains(&self.days) || !(1..=24).contains(&self.every_hours) || self.from.max(self.to) >= 1440 {
            bail!("Those settings can't be used");
        }
        Ok(())
    }

    /// Oldest first: the camera overwrites those first when the card is full.
    fn dates(&self, today: NaiveDate) -> Vec<NaiveDate> {
        (0..self.days).rev().filter_map(|back| today.checked_sub_days(Days::new(back.into()))).collect()
    }
}

/// How the last run went.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Last {
    pub at: DateTime<Local>,
    pub saved: usize,
    pub problem: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Book {
    pub plan: Plan,
    pub last: Option<Last>,
}

impl Book {
    pub fn next(&self) -> Option<DateTime<Local>> {
        let last = self.last.as_ref().map_or(DateTime::UNIX_EPOCH.into(), |l| l.at);
        self.plan.on.then(|| last + chrono::Duration::hours(self.plan.every_hours.into()))
    }
}

pub struct Auto {
    file: PathBuf,
    busy: Mutex<()>,
}

impl Auto {
    pub fn new(file: PathBuf) -> Self {
        Self { file, busy: Mutex::default() }
    }

    pub fn book(&self) -> Book {
        std::fs::read(&self.file).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    fn change(&self, f: impl FnOnce(&mut Book)) -> Result<()> {
        let mut book = self.book();
        f(&mut book);
        crate::config::write_atomic(&self.file, &serde_json::to_vec_pretty(&book)?)
    }

    pub fn set(&self, plan: Plan) -> Result<()> {
        plan.check()?;
        let _one = self.busy.lock().unwrap();
        self.change(|b| b.plan = plan)
    }

    /// Call this every few seconds. Notes how a run ended, and starts the next one when it is time.
    pub fn tick(&self, card: &Card, place: impl FnOnce() -> Place) -> Result<()> {
        let _one = self.busy.lock().unwrap();
        if let Some(r) = card.take_report() {
            self.change(|b| {
                // Repeated wrong logins could lock the camera, so wait for the owner.
                b.plan.on &= !r.refused;
                b.last = Some(Last { at: b.last.as_ref().map_or_else(Local::now, |l| l.at), saved: r.saved, problem: r.problem });
            })?;
        }
        let due = self.book().next().is_some_and(|t| t <= Local::now());
        // Don't take the list away from someone who is choosing recordings.
        if due && card.unused_for(Duration::from_secs(300)) {
            self.start(card, place())?;
        }
        Ok(())
    }

    pub fn run_now(&self, card: &Card, place: Place) -> Result<()> {
        let _one = self.busy.lock().unwrap();
        self.start(card, place)
    }

    fn start(&self, card: &Card, place: Place) -> Result<()> {
        let plan = self.book().plan;
        // Noted before it begins, so that a crash can't make it start over and over.
        self.change(|b| b.last = Some(Last { at: Local::now(), saved: 0, problem: Some("It didn't finish".into()) }))?;
        if !card.auto(plan.dates(Local::now().date_naive()), (plan.from, plan.to), place) {
            self.change(|b| b.last.as_mut().unwrap().problem = Some("The card was in use".into()))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plans() {
        let today = NaiveDate::from_ymd_opt(2026, 1, 1).unwrap();
        let dates = Plan { days: 2, ..Default::default() }.dates(today);
        assert_eq!(dates.iter().map(|d| d.to_string()).collect::<Vec<_>>(), ["2025-12-31", "2026-01-01"]);
        for bad in [Plan { days: 0, ..Default::default() }, Plan { every_hours: 0, ..Default::default() }, Plan { to: 1440, ..Default::default() }] {
            assert!(bad.check().is_err(), "{bad:?}");
        }
        let mut book = Book::default();
        assert!(book.next().is_none(), "off until the owner switches it on");
        book.plan.on = true;
        assert!(book.next().unwrap() < Local::now(), "starts right away");
        book.last = Some(Last { at: Local::now(), saved: 0, problem: None });
        assert!(book.next().unwrap() > Local::now() + chrono::Duration::hours(5));
    }
}
