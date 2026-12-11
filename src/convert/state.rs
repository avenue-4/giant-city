//! Stage 4: the city-wide state of the giant city, merged from its source cities.
//!
//! * Treasury: the sum of the funds minus the outstanding bond principal of every source (the bonds are settled).
//! * Date: the latest source date; birth date: the earliest.
//! * Taxes: per tax group, the average of the source rates weighted by population (a plain average when none of
//!   the cities that set the group has any population).
//! * Ordinances: the union of the available and of the enacted ones.
//! * City serial number: a new non-zero number derived from the name and the source serial numbers.
//! * History, advisors and disasters start fresh.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

/// The city-wide state one source city contributes.
#[derive(Clone, Debug, PartialEq)]
pub struct SourceCityState {
    /// The city's name.
    pub name: String,
    /// The city's serial number in the region; 0 for a city never founded.
    pub city_serial_number: u32,
    /// Cash in the treasury; negative when in debt.
    pub funds: i64,
    /// Principal of the bonds still unpaid.
    pub outstanding_bond_principal: i64,
    /// Current simulation date, in days.
    pub date: u32,
    /// Date the city was founded, in days.
    pub birth_date: u32,
    /// The city's population.
    pub population: u64,
    /// Tax rate per tax group.
    pub taxes: BTreeMap<u32, f32>,
    /// Ids of the ordinances the city may enact.
    pub available_ordinances: BTreeSet<u32>,
    /// Ids of the ordinances the city has enacted.
    pub enacted_ordinances: BTreeSet<u32>,
}

/// Which parts of the merged city start from scratch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResetSections {
    /// The city's history starts empty.
    pub history: bool,
    /// The advisors start afresh.
    pub advisors: bool,
    /// The disaster state starts afresh.
    pub disasters: bool,
}

/// Why the states could not be merged.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StateError {
    /// No source city was given.
    NoSources,
    /// The summed treasury does not fit in an `i64`.
    TreasuryOverflow,
    /// The summed population does not fit in a `u64`.
    PopulationOverflow,
}

impl fmt::Display for StateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoSources => f.write_str("there is no source city to merge"),
            Self::TreasuryOverflow => f.write_str("the treasury of the merged city does not fit in 64 bits"),
            Self::PopulationOverflow => f.write_str("the population of the merged city does not fit in 64 bits"),
        }
    }
}

impl std::error::Error for StateError {}

/// The city-wide state of the giant city.
#[derive(Clone, Debug, PartialEq)]
pub struct MergedCityState {
    /// The sources' funds minus their unpaid bond principal, summed.
    pub treasury: i64,
    /// The latest simulation date of the sources, in days.
    pub date: u32,
    /// The earliest founding date of the founded sources, in days.
    pub birth_date: u32,
    /// The sources' populations, summed.
    pub population: u64,
    /// Tax rate per tax group, averaged over the sources weighted by population.
    pub taxes: BTreeMap<u32, f32>,
    /// Ordinances available in any source.
    pub available_ordinances: BTreeSet<u32>,
    /// Ordinances enacted in any source.
    pub enacted_ordinances: BTreeSet<u32>,
    /// A serial number no source city uses.
    pub city_serial_number: u32,
    /// Which parts of the city start from scratch.
    pub reset: ResetSections,
}

fn fnv(hash: u64, bytes: &[u8]) -> u64 {
    bytes.iter().fold(hash, |h, &b| (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3))
}

/// A non-zero serial that is deterministic in `(name, serials)`, independent of their order, and different from
/// every source serial.
fn fresh_serial(name: &str, serials: &[u32]) -> u32 {
    let mut sorted = serials.to_vec();
    sorted.sort_unstable();
    let mut salt = 0u32;
    loop {
        let mut h = fnv(0xcbf2_9ce4_8422_2325, name.as_bytes());
        for s in &sorted {
            h = fnv(h, &s.to_le_bytes());
        }
        h = fnv(h, &salt.to_le_bytes());
        let serial = ((h >> 32) ^ h) as u32;
        if serial != 0 && !sorted.contains(&serial) {
            return serial;
        }
        salt += 1;
    }
}

impl MergedCityState {
    /// Merges the sources into the state of a giant city named after them.
    pub fn merge(sources: &[SourceCityState]) -> Result<Self, StateError> {
        let mut names: Vec<&str> = sources.iter().map(|s| s.name.as_str()).collect();
        names.sort_unstable();
        Self::merge_named(&names.join("+"), sources)
    }

    /// Merges the sources into the state of the giant city called `name`.
    pub fn merge_named(name: &str, sources: &[SourceCityState]) -> Result<Self, StateError> {
        let first = sources.first().ok_or(StateError::NoSources)?;
        let mut treasury = 0i64;
        let mut population = 0u64;
        let mut date = first.date;
        let mut available = BTreeSet::new();
        let mut enacted = BTreeSet::new();
        // Per tax group: (Σ rate × population, Σ population, Σ rate, number of cities).
        let mut tax_sums: BTreeMap<u32, (f64, u64, f64, u32)> = BTreeMap::new();
        for s in sources {
            treasury = treasury
                .checked_add(s.funds)
                .and_then(|t| t.checked_sub(s.outstanding_bond_principal))
                .ok_or(StateError::TreasuryOverflow)?;
            population = population.checked_add(s.population).ok_or(StateError::PopulationOverflow)?;
            date = date.max(s.date);
            available.extend(&s.available_ordinances);
            enacted.extend(&s.enacted_ordinances);
            for (&group, &rate) in &s.taxes {
                let e = tax_sums.entry(group).or_insert((0.0, 0, 0.0, 0));
                e.0 += f64::from(rate) * s.population as f64;
                e.1 += s.population;
                e.2 += f64::from(rate);
                e.3 += 1;
            }
        }
        let taxes = tax_sums
            .into_iter()
            .map(|(group, (weighted, pop, plain, n))| {
                let rate = if pop == 0 { plain / f64::from(n) } else { weighted / pop as f64 };
                (group, rate as f32)
            })
            .collect();
        // Only a founded city (one with a serial) has a birth date; a city never founded holds 0 there.
        let earliest = |founded_only: bool| {
            sources.iter().filter(|s| !founded_only || s.city_serial_number != 0).map(|s| s.birth_date).min()
        };
        let birth_date = earliest(true).or_else(|| earliest(false)).unwrap_or(first.birth_date);
        let serials: Vec<u32> = sources.iter().map(|s| s.city_serial_number).collect();
        Ok(Self {
            treasury,
            date,
            birth_date,
            population,
            taxes,
            available_ordinances: available,
            enacted_ordinances: enacted,
            city_serial_number: fresh_serial(name, &serials),
            reset: ResetSections { history: true, advisors: true, disasters: true },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn src(name: &str, serial: u32, funds: i64, bonds: i64, pop: u64) -> SourceCityState {
        SourceCityState {
            name: name.to_owned(),
            city_serial_number: serial,
            funds,
            outstanding_bond_principal: bonds,
            date: 100,
            birth_date: 50,
            population: pop,
            taxes: BTreeMap::new(),
            available_ordinances: BTreeSet::new(),
            enacted_ordinances: BTreeSet::new(),
        }
    }

    #[test]
    fn bonds_are_settled_into_the_treasury() {
        let m = MergedCityState::merge(&[src("a", 1, 100_000, 30_000, 1), src("b", 2, 50_000, 10_000, 1)]).unwrap();
        assert_eq!(m.treasury, 110_000);
    }

    #[test]
    fn treasury_can_end_up_negative() {
        let m = MergedCityState::merge(&[src("a", 1, 1_000, 30_000, 1), src("b", 2, -500, 0, 1)]).unwrap();
        assert_eq!(m.treasury, -29_500);
    }

    #[test]
    fn treasury_overflow_is_an_error_not_a_wrap() {
        let r = MergedCityState::merge(&[src("a", 1, i64::MAX, 0, 1), src("b", 2, 1, 0, 1)]);
        assert_eq!(r, Err(StateError::TreasuryOverflow));
        let r = MergedCityState::merge(&[src("a", 1, i64::MIN, 1, 1)]);
        assert_eq!(r, Err(StateError::TreasuryOverflow));
    }

    #[test]
    fn no_sources_is_an_error() {
        assert_eq!(MergedCityState::merge(&[]), Err(StateError::NoSources));
    }

    #[test]
    fn dates_take_latest_and_earliest() {
        let mut a = src("a", 1, 0, 0, 1);
        let mut b = src("b", 2, 0, 0, 1);
        a.date = 400;
        a.birth_date = 90;
        b.date = 300;
        b.birth_date = 20;
        let m = MergedCityState::merge(&[a, b]).unwrap();
        assert_eq!((m.date, m.birth_date), (400, 20));
    }

    /// A city that was never founded has no birth date (0, its serial is 0 too); it must not make the giant city
    /// older than every founded city it is made of.
    #[test]
    fn unfounded_sources_leave_the_birth_date_to_the_founded_ones() {
        let mut founded = src("a", 7, 0, 0, 1);
        founded.birth_date = 500;
        let mut unfounded = src("b", 0, 0, 0, 0);
        (unfounded.date, unfounded.birth_date) = (0, 0);
        let m = MergedCityState::merge(&[unfounded.clone(), founded]).unwrap();
        assert_eq!((m.date, m.birth_date), (100, 500));
        let m = MergedCityState::merge(&[unfounded.clone(), unfounded]).unwrap();
        assert_eq!((m.date, m.birth_date), (0, 0));
    }

    #[test]
    fn taxes_are_weighted_by_population() {
        let mut a = src("a", 1, 0, 0, 3_000);
        let mut b = src("b", 2, 0, 0, 1_000);
        a.taxes.insert(0, 8.0);
        b.taxes.insert(0, 12.0);
        let m = MergedCityState::merge(&[a, b]).unwrap();
        assert_eq!(m.taxes[&0], 9.0);
        assert_eq!(m.population, 4_000);
    }

    #[test]
    fn taxes_fall_back_to_a_plain_average_without_population() {
        let mut a = src("a", 1, 0, 0, 0);
        let mut b = src("b", 2, 0, 0, 0);
        a.taxes.insert(3, 6.0);
        b.taxes.insert(3, 10.0);
        let m = MergedCityState::merge(&[a, b]).unwrap();
        assert_eq!(m.taxes[&3], 8.0);
    }

    #[test]
    fn a_group_set_by_one_city_keeps_its_rate() {
        let mut a = src("a", 1, 0, 0, 10);
        a.taxes.insert(1, 7.5);
        let b = src("b", 2, 0, 0, 90);
        let m = MergedCityState::merge(&[a, b]).unwrap();
        assert_eq!(m.taxes[&1], 7.5);
    }

    #[test]
    fn ordinances_are_unions() {
        let mut a = src("a", 1, 0, 0, 1);
        let mut b = src("b", 2, 0, 0, 1);
        a.available_ordinances.extend([1, 2]);
        b.available_ordinances.extend([2, 3]);
        a.enacted_ordinances.insert(1);
        b.enacted_ordinances.insert(3);
        let m = MergedCityState::merge(&[a, b]).unwrap();
        assert_eq!(m.available_ordinances, BTreeSet::from([1, 2, 3]));
        assert_eq!(m.enacted_ordinances, BTreeSet::from([1, 3]));
    }

    #[test]
    fn serial_is_deterministic_nonzero_and_fresh() {
        let a = src("a", 1, 0, 0, 1);
        let b = src("b", 2, 0, 0, 1);
        let m1 = MergedCityState::merge(&[a.clone(), b.clone()]).unwrap();
        let m2 = MergedCityState::merge(&[b.clone(), a.clone()]).unwrap();
        assert_eq!(m1.city_serial_number, m2.city_serial_number);
        assert_ne!(m1.city_serial_number, 0);
        assert!(![1, 2].contains(&m1.city_serial_number));
        let other = MergedCityState::merge_named("Other", &[a, b]).unwrap();
        assert_ne!(other.city_serial_number, m1.city_serial_number);
    }

    #[test]
    fn history_advisors_and_disasters_are_reset() {
        let m = MergedCityState::merge(&[src("a", 1, 0, 0, 1)]).unwrap();
        assert_eq!(m.reset, ResetSections { history: true, advisors: true, disasters: true });
    }
}
