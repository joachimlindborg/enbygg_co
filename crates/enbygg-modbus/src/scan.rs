//! Scanning a device for registers nobody documented: read a range in blocks, split the blocks a
//! device refuses until each register is tried on its own, and keep every value that came back.
//! Scanning only reads.
//!
//! The caller does the I/O: it asks [`Scan::next`] for a request, sends it, and hands the outcome
//! to [`Scan::answered`] or [`Scan::refused`]. [`compare`] says which registers changed between
//! two scans, which is how a register is matched to what it means: scan, change something on the
//! device, scan again.

use std::collections::{BTreeMap, VecDeque};

use serde::Serialize;

use crate::Table;

/// Blocks a refused block is split into, before single registers.
const SPLIT: u16 = 8;
/// Requests in a row with no answer at all, before a scan that never had one gives up.
const SILENT_START: u32 = 3;
/// Requests in a row with no answer at all, before any scan gives up.
const SILENT_ANY: u32 = 20;

/// How a request went, for [`Scan::refused`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// The device answered with an exception: it is there, the addresses are not.
    Exception,
    /// No answer.
    Silence,
}

/// A scan of one table of one device.
#[derive(Debug, Clone)]
pub struct Scan {
    table: Table,
    first: u16,
    last: u16,
    queue: VecDeque<(u16, u16)>,
    values: BTreeMap<u16, u16>,
    requests: u32,
    answered: u32,
    silent_run: u32,
    failed: Option<String>,
}

impl Scan {
    /// Scan `first..=last` of `table`, `block` registers (or bits) a request at most.
    pub fn new(table: Table, first: u16, last: u16, block: u16) -> Result<Self, String> {
        if last < first {
            return Err(format!(
                "the range ends ({last}) before it starts ({first})"
            ));
        }
        let block = block.clamp(1, table.max_read());
        let mut queue = VecDeque::new();
        let mut at = u32::from(first);
        while at <= u32::from(last) {
            let count = (u32::from(last) - at + 1).min(u32::from(block));
            // Both fit in u16: `at <= last` and `count <= block`.
            queue.push_back((at as u16, count as u16));
            at += count;
        }
        Ok(Self {
            table,
            first,
            last,
            queue,
            values: BTreeMap::new(),
            requests: 0,
            answered: 0,
            silent_run: 0,
            failed: None,
        })
    }

    pub fn table(&self) -> Table {
        self.table
    }

    /// The next read: `(address, count)`, or `None` when the scan is done or gave up.
    pub fn next(&self) -> Option<(u16, u16)> {
        if self.failed.is_some() {
            return None;
        }
        self.queue.front().copied()
    }

    /// The answer to [`Scan::next`]'s read: one value per register (a bit is 0 or 1).
    pub fn answered(&mut self, values: &[u16]) {
        let Some((address, count)) = self.queue.pop_front() else {
            return;
        };
        self.requests += 1;
        self.answered += 1;
        self.silent_run = 0;
        for (i, v) in values.iter().take(usize::from(count)).enumerate() {
            // `i < count`, so the sum stays within the block.
            self.values.insert(address.wrapping_add(i as u16), *v);
        }
    }

    /// [`Scan::next`]'s read failed: try its registers in smaller pieces, or skip a single one.
    pub fn refused(&mut self, how: Refusal) {
        let Some((address, count)) = self.queue.pop_front() else {
            return;
        };
        self.requests += 1;
        match how {
            Refusal::Exception => {
                self.answered += 1;
                self.silent_run = 0;
            }
            Refusal::Silence => {
                self.silent_run += 1;
                let limit = if self.answered == 0 {
                    SILENT_START
                } else {
                    SILENT_ANY
                };
                if self.silent_run >= limit {
                    self.failed = Some(if self.answered == 0 {
                        "the unit does not answer: check the wiring (A to A, B to B), the unit \
                         address and the speed"
                            .into()
                    } else {
                        format!(
                            "the unit stopped answering after {} requests in a row",
                            self.silent_run
                        )
                    });
                    return;
                }
            }
        }
        if count == 1 {
            return;
        }
        let piece = if count > SPLIT { SPLIT } else { 1 };
        let mut pieces = Vec::new();
        let mut at = 0;
        while at < count {
            let n = piece.min(count - at);
            pieces.push((address.wrapping_add(at), n));
            at += n;
        }
        for p in pieces.into_iter().rev() {
            self.queue.push_front(p);
        }
    }

    pub fn is_done(&self) -> bool {
        self.failed.is_some() || self.queue.is_empty()
    }

    /// Why the scan gave up, if it did.
    pub fn failed(&self) -> Option<&str> {
        self.failed.as_deref()
    }

    /// Every register that answered, and its value.
    pub fn values(&self) -> &BTreeMap<u16, u16> {
        &self.values
    }

    /// Requests sent so far.
    pub fn requests(&self) -> u32 {
        self.requests
    }

    /// What the scan found, ready to show.
    pub fn report(&self) -> Report {
        Report {
            table: table_name(self.table),
            first: self.first,
            last: self.last,
            requests: self.requests,
            found: self.values.len(),
            failed: self.failed.clone(),
            registers: self
                .values
                .iter()
                .map(|(&address, &value)| Found {
                    address,
                    value,
                    signed: value as i16,
                    hex: format!("0x{value:04X}"),
                })
                .collect(),
        }
    }
}

/// A scan's result.
#[derive(Debug, Clone, Serialize)]
pub struct Report {
    pub table: &'static str,
    pub first: u16,
    pub last: u16,
    pub requests: u32,
    pub found: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failed: Option<String>,
    pub registers: Vec<Found>,
}

/// One register that answered, as unsigned, signed and hex: which one it means is up to the
/// device.
#[derive(Debug, Clone, Serialize)]
pub struct Found {
    pub address: u16,
    pub value: u16,
    pub signed: i16,
    pub hex: String,
}

/// A register that differs between two scans: `None` where one scan had no value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Change {
    pub address: u16,
    pub before: Option<u16>,
    pub after: Option<u16>,
}

/// The registers that changed from `before` to `after`.
pub fn compare(before: &BTreeMap<u16, u16>, after: &BTreeMap<u16, u16>) -> Vec<Change> {
    let mut out = Vec::new();
    for (&address, &v) in after {
        let b = before.get(&address).copied();
        if b != Some(v) {
            out.push(Change {
                address,
                before: b,
                after: Some(v),
            });
        }
    }
    for (&address, &v) in before {
        if !after.contains_key(&address) {
            out.push(Change {
                address,
                before: Some(v),
                after: None,
            });
        }
    }
    out.sort_by_key(|c| c.address);
    out
}

/// The table's name as profiles and settings spell it.
pub fn table_name(t: Table) -> &'static str {
    match t {
        Table::Holding => "holding",
        Table::Input => "input",
        Table::Coils => "coil",
        Table::DiscreteInputs => "discrete",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A device with registers at 10–19 and 300–302 only, refusing reads that touch anything else.
    fn device(address: u16, count: u16) -> Option<Vec<u16>> {
        let ok = |a: u16| (10..20).contains(&a) || (300..303).contains(&a);
        (address..address + count)
            .all(ok)
            .then(|| (address..address + count).map(|a| a * 2).collect())
    }

    fn run(scan: &mut Scan) {
        while let Some((a, n)) = scan.next() {
            match device(a, n) {
                Some(v) => scan.answered(&v),
                None => scan.refused(Refusal::Exception),
            }
        }
    }

    #[test]
    fn finds_the_registers_between_refused_gaps() {
        let mut scan = Scan::new(Table::Holding, 0, 399, 50).unwrap();
        run(&mut scan);
        assert!(scan.is_done() && scan.failed().is_none());
        let found: Vec<u16> = scan.values().keys().copied().collect();
        let want: Vec<u16> = (10..20).chain(300..303).collect();
        assert_eq!(found, want);
        assert_eq!(scan.values()[&301], 602);
        // A device that refuses gaps costs about one request per missing register, no more.
        assert!(
            scan.requests() <= 400 * 6 / 5,
            "{} requests",
            scan.requests()
        );
        let report = scan.report();
        assert_eq!(report.found, 13);
        assert_eq!(report.registers[0].hex, "0x0014");
    }

    #[test]
    fn a_silent_unit_gives_up_quickly() {
        let mut scan = Scan::new(Table::Input, 0, 1999, 100).unwrap();
        while scan.next().is_some() {
            scan.refused(Refusal::Silence);
        }
        assert_eq!(scan.requests(), 3);
        assert!(scan.failed().unwrap().contains("does not answer"));
    }

    #[test]
    fn the_range_and_block_are_checked() {
        assert!(Scan::new(Table::Holding, 10, 5, 50).is_err());
        let scan = Scan::new(Table::Holding, 0, 999, 500).unwrap();
        assert_eq!(scan.next(), Some((0, 125)));
        let last = Scan::new(Table::Holding, 65_530, 65_535, 50).unwrap();
        assert_eq!(last.next(), Some((65_530, 6)));
    }

    #[test]
    fn compare_shows_what_changed() {
        let a = BTreeMap::from([(1, 10), (2, 20), (3, 30)]);
        let b = BTreeMap::from([(1, 10), (2, 21), (4, 40)]);
        let c = compare(&a, &b);
        assert_eq!(
            c,
            vec![
                Change {
                    address: 2,
                    before: Some(20),
                    after: Some(21)
                },
                Change {
                    address: 3,
                    before: Some(30),
                    after: None
                },
                Change {
                    address: 4,
                    before: None,
                    after: Some(40)
                },
            ]
        );
    }
}
