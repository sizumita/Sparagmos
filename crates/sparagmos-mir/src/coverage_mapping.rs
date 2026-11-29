//! Coverage mapping data for one program, captured from the
//! compiler's coverage instrumentation (the data rustc's codegen
//! turns into the LLVM coverage mapping sections; see
//! `rustc_middle::mir::coverage` and the `coverageinfo::mapgen`
//! code that consumes it).
//!
//! The driver records this table when the crate was compiled with
//! `-C instrument-coverage`; without instrumentation there is no
//! coverage data and the table is empty. The interpreter counts
//! physical-counter hits while executing the program's
//! [`StatementKind::Coverage`](crate::StatementKind::Coverage)
//! statements, and the counts together with this table reproduce
//! both coverage outputs compiletest judges: the coverage-mapping
//! dump (`coverage-dump`) and the `llvm-cov` text report. Nothing
//! in the table is estimated: mappings, counter terms and
//! expressions are the compiler's own, transcribed verbatim.

/// A coverage counter term: how the execution count of the basic
/// coverage block (BCB) it is attached to is derived from the
/// program's physical counters at report time.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CovTerm {
    /// The constant zero (the BCB is never counted, or its counter
    /// was optimised away).
    Zero,
    /// The value of physical counter `n`.
    Counter(u32),
    /// The value of counter expression `n` (see
    /// [`CovFunction::expressions`]); the expression's operator is
    /// part of the expression, not of the term.
    Expression(u32),
}

/// One counter expression of a function: `lhs op rhs`, where `op`
/// is subtraction when `subtract` is set and addition otherwise.
/// Operands are terms; an operand that names another expression
/// carries that expression's own operator when rendered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CovExpression {
    pub lhs: CovTerm,
    pub subtract: bool,
    pub rhs: CovTerm,
}

/// What a coverage mapping attaches its counter(s) to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CovMappingKind {
    /// A code region counted by the term of `bcb`.
    Code { bcb: u32 },
    /// A branch region counted by the terms of the true and
    /// false BCBs.
    Branch { true_bcb: u32, false_bcb: u32 },
}

/// One coverage mapping: a source region and the counter(s) that
/// count its executions. Line and column numbers are 1-based;
/// columns are byte columns, as the LLVM coverage mapping format
/// stores them. `file` is a global file id into
/// [`CoverageMapping::files`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CovMapping {
    pub kind: CovMappingKind,
    pub file: u32,
    pub start_line: u32,
    pub start_col: u32,
    pub end_line: u32,
    pub end_col: u32,
}

/// The coverage record of one function instance (one entry of
/// the coverage mapping's function table).
#[derive(Clone, Debug, PartialEq)]
pub struct CovFunction {
    /// The instance's mangled symbol name: the record's identity
    /// and the sort key the global file table is built in.
    pub symbol: String,
    /// The demangled name, as the coverage outputs print it.
    pub name: String,
    /// Whether the function participates in codegen. An unused
    /// function's mappings all count as zero (its record exists
    /// so the function still appears in reports).
    pub is_used: bool,
    /// Whether the record lives only in the linked binary's
    /// coverage mapping, not in this crate's own mapping dump:
    /// a foreign instance that was not monomorphised in this
    /// crate (its record was emitted by its home crate's
    /// codegen, and merged into the executable at link time).
    /// The coverage-run report includes such records; the
    /// coverage-map dump of this crate's IR does not.
    pub binary_only: bool,
    /// Whether this record is the home-crate copy of a split
    /// record pair: the instance was monomorphised both by its
    /// home crate and by another crate in the same binary, so
    /// the native coverage mapping carries two records for it
    /// (same symbol, one per codegen), and llvm-cov renders one
    /// instantiation subview per record. The copy is
    /// binary-only (the home crate emitted it, not this one);
    /// the interpreter counts an execution into this copy when
    /// the coverage statement runs in a home-crate context, and
    /// into the pair's other record otherwise.
    pub split_home_copy: bool,
    /// The program keys of the converted bodies whose execution
    /// feeds this record's counters (an instance can be
    /// converted under more than one key; executing any of them
    /// counts for this record). Empty for unused functions and
    /// for instances the conversion did not produce (their
    /// counters stay zero).
    pub body_names: Vec<String>,
    /// The function's counter expressions, in the compiler's
    /// order (the order the mapping format encodes them, before
    /// the writer's minimisation).
    pub expressions: Vec<CovExpression>,
    /// The function's mappings, in the compiler's order.
    pub mappings: Vec<CovMapping>,
    /// Per-BCB counter term (index = BCB), as the compiler's
    /// codegen info assigned it; `None` where no term was
    /// assigned (such a BCB is not referred to by any mapping).
    pub term_for_bcb: Vec<Option<CovTerm>>,
    /// Per-BCB physical counter (index = BCB): the counter the
    /// BCB's coverage statement increments when executed.
    pub counter_for_bcb: Vec<Option<u32>>,
    /// The number of physical counters the function was assigned.
    pub num_counters: u32,
}

impl CovFunction {
    /// The counter term a mapping BCB counts with in this record:
    /// unused functions count everything as zero, as the native
    /// codegen emits for them.
    pub fn term_of(&self, bcb: u32) -> CovTerm {
        if !self.is_used {
            return CovTerm::Zero;
        }
        self.term_for_bcb
            .get(bcb as usize)
            .copied()
            .flatten()
            .unwrap_or(CovTerm::Zero)
    }

    /// Evaluate a counter term against this function's physical
    /// counter values (indexed by counter id). Expression values
    /// saturate at zero for subtraction, as LLVM's counter
    /// evaluation does.
    pub fn eval_term(&self, term: CovTerm, counters: &[u64]) -> u64 {
        match term {
            CovTerm::Zero => 0,
            CovTerm::Counter(id) => counters.get(id as usize).copied().unwrap_or(0),
            CovTerm::Expression(id) => {
                let Some(expr) = self.expressions.get(id as usize) else {
                    return 0;
                };
                let lhs = self.eval_term(expr.lhs, counters);
                let rhs = self.eval_term(expr.rhs, counters);
                if expr.subtract {
                    lhs.saturating_sub(rhs)
                } else {
                    lhs.saturating_add(rhs)
                }
            }
        }
    }

    /// The execution count of one BCB under the given physical
    /// counter values.
    pub fn bcb_count(&self, bcb: u32, counters: &[u64]) -> u64 {
        self.eval_term(self.term_of(bcb), counters)
    }
}

/// The coverage mapping table of one program.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CoverageMapping {
    /// The global file table, in the order the native codegen
    /// builds it: entry 0 is the compilation working directory
    /// (the format's base directory), the remaining entries are
    /// the source files the functions' mappings refer to, in
    /// first-appearance order over the records sorted by symbol
    /// name. A mapping's `file` field indexes this table.
    pub files: Vec<String>,
    /// One record per function instance that carries coverage
    /// data, in symbol-name order.
    pub functions: Vec<CovFunction>,
}

impl CoverageMapping {
    pub fn is_empty(&self) -> bool {
        self.functions.is_empty()
    }

    /// The record whose counters the named body feeds, if any.
    pub fn record_for_body(&self, body_name: &str) -> Option<usize> {
        self.functions
            .iter()
            .position(|f| f.body_names.iter().any(|n| n == body_name))
    }

    /// Merge another compilation's table and execution counts
    /// into this one, the way `llvm-cov` merges the coverage
    /// mappings of every object file of a linked test: a record
    /// whose identity — symbol, counter expressions, per-BCB
    /// terms and physical counters, and mappings (compared with
    /// file ids resolved through each table's own file table) —
    /// matches a record already present is the same function
    /// materialised by two compilations, and its physical
    /// counts add into the existing record (the merged record
    /// is used when either side is). A record whose symbol is
    /// already carried by an earlier compilation under a
    /// different mapping is dropped: the native reader keys a
    /// function by its name and mapping hash, and a later
    /// object whose record for that name hashes differently
    /// contributes nothing (the clash that leaves a doctest's
    /// own `main` unshown when the generated doctest mains
    /// share its name). Records of one and the same compilation
    /// never drop each other (a split record pair shares its
    /// symbol within one table). A record with no match is
    /// appended, its mappings rewritten onto this table's file
    /// table (extended by path, in first-appearance order).
    /// `counts` and `other_counts` are the per-record physical
    /// counter vectors belonging to `self` and `other`; both
    /// are indexed by record position in their own table.
    pub fn merge(
        &mut self,
        other: &CoverageMapping,
        counts: &mut Vec<Vec<u64>>,
        other_counts: &[Vec<u64>],
    ) {
        // The symbols an earlier compilation already placed:
        // an incoming record naming one of them under a
        // different mapping is dropped (see above). Records
        // appended by this very merge are not in the set, so a
        // split pair inside `other` keeps both halves.
        let earlier_symbols: std::collections::HashSet<String> =
            self.functions.iter().map(|f| f.symbol.clone()).collect();
        // Resolve the other table's file ids onto this table's,
        // extending the file table by path where a file is new.
        let mut file_remap: Vec<u32> = Vec::with_capacity(other.files.len());
        for path in &other.files {
            let id = match self.files.iter().position(|p| p == path) {
                Some(pos) => pos as u32,
                None => {
                    self.files.push(path.clone());
                    (self.files.len() - 1) as u32
                }
            };
            file_remap.push(id);
        }
        for (index, function) in other.functions.iter().enumerate() {
            let mut remapped = function.clone();
            for mapping in &mut remapped.mappings {
                mapping.file = file_remap[mapping.file as usize];
            }
            let other_values: &[u64] = other_counts.get(index).map(Vec::as_slice).unwrap_or(&[]);
            let existing = self.functions.iter().position(|f| {
                f.symbol == remapped.symbol
                    && f.expressions == remapped.expressions
                    && f.term_for_bcb == remapped.term_for_bcb
                    && f.counter_for_bcb == remapped.counter_for_bcb
                    && f.num_counters == remapped.num_counters
                    && f.mappings == remapped.mappings
            });
            if existing.is_none() && earlier_symbols.contains(remapped.symbol.as_str()) {
                // Same name as an earlier compilation's record,
                // different mapping: the native reader drops it.
                continue;
            }
            match existing {
                Some(pos) => {
                    let record = &mut self.functions[pos];
                    record.is_used |= remapped.is_used;
                    record.binary_only &= remapped.binary_only;
                    for name in remapped.body_names {
                        if !record.body_names.contains(&name) {
                            record.body_names.push(name);
                        }
                    }
                    let mine = counts.get_mut(pos);
                    match mine {
                        Some(values) => {
                            if values.len() < other_values.len() {
                                values.resize(other_values.len(), 0);
                            }
                            for (dst, src) in values.iter_mut().zip(other_values.iter()) {
                                *dst = dst.saturating_add(*src);
                            }
                        }
                        None => {
                            while counts.len() <= pos {
                                counts.push(Vec::new());
                            }
                            counts[pos] = other_values.to_vec();
                        }
                    }
                }
                None => {
                    counts.resize(self.functions.len(), Vec::new());
                    self.functions.push(remapped);
                    counts.push(other_values.to_vec());
                }
            }
        }
    }
}

#[cfg(test)]
mod merge_tests {
    use super::*;

    fn record(symbol: &str, file: u32, line: u32, counters: u32) -> CovFunction {
        CovFunction {
            symbol: symbol.to_string(),
            name: symbol.to_string(),
            is_used: true,
            binary_only: false,
            split_home_copy: false,
            body_names: vec![symbol.to_string()],
            expressions: Vec::new(),
            mappings: vec![CovMapping {
                kind: CovMappingKind::Code { bcb: 0 },
                file,
                start_line: line,
                start_col: 1,
                end_line: line,
                end_col: 10,
            }],
            term_for_bcb: vec![Some(CovTerm::Counter(0))],
            counter_for_bcb: vec![Some(0)],
            num_counters: counters,
        }
    }

    fn table(files: &[&str], functions: Vec<CovFunction>) -> CoverageMapping {
        CoverageMapping {
            files: files.iter().map(|s| s.to_string()).collect(),
            functions,
        }
    }

    #[test]
    fn identical_records_sum_their_counts() {
        let mut mine = table(&["cwd", "a.rs"], vec![record("f", 1, 3, 1)]);
        let other = table(&["cwd", "a.rs"], vec![record("f", 1, 3, 1)]);
        let mut counts = vec![vec![2]];
        mine.merge(&other, &mut counts, &[vec![5]]);
        assert_eq!(mine.functions.len(), 1);
        assert_eq!(counts, vec![vec![7]]);
    }

    #[test]
    fn new_files_are_appended_and_mappings_remapped() {
        let mut mine = table(&["cwd", "a.rs"], vec![record("f", 1, 3, 1)]);
        let other = table(&["cwd", "b.rs"], vec![record("g", 1, 4, 1)]);
        let mut counts = vec![vec![2]];
        mine.merge(&other, &mut counts, &[vec![1]]);
        assert_eq!(mine.files, vec!["cwd", "a.rs", "b.rs"]);
        assert_eq!(mine.functions[1].mappings[0].file, 2);
        assert_eq!(counts, vec![vec![2], vec![1]]);
    }

    #[test]
    fn a_clashing_record_from_a_later_compilation_is_dropped() {
        // Two compilations carrying the same symbol under
        // different mappings (the doctest `main` clash): the
        // later record contributes nothing.
        let mut mine = table(&["cwd", "a.rs"], vec![record("f", 1, 3, 1)]);
        let other = table(&["cwd", "a.rs"], vec![record("f", 1, 9, 1)]);
        let mut counts = vec![vec![2]];
        mine.merge(&other, &mut counts, &[vec![5]]);
        assert_eq!(mine.functions.len(), 1);
        assert_eq!(mine.functions[0].mappings[0].start_line, 3);
        assert_eq!(counts, vec![vec![2]]);
    }

    #[test]
    fn a_split_pair_within_one_compilation_keeps_both_records() {
        // The same symbol twice in ONE table (a split record
        // pair) is not a cross-compilation clash: both records
        // survive a merge into an empty table.
        let mut mine = table(&["cwd", "a.rs"], vec![]);
        let other = table(
            &["cwd", "a.rs"],
            vec![record("f", 1, 3, 1), record("f", 1, 9, 1)],
        );
        let mut counts = vec![];
        mine.merge(&other, &mut counts, &[vec![2], vec![5]]);
        assert_eq!(mine.functions.len(), 2);
        assert_eq!(counts, vec![vec![2], vec![5]]);
    }

    #[test]
    fn an_unused_twin_merges_into_the_used_record() {
        let mut unused = record("f", 1, 3, 1);
        unused.is_used = false;
        let mut mine = table(&["cwd", "a.rs"], vec![unused]);
        let other = table(&["cwd", "a.rs"], vec![record("f", 1, 3, 1)]);
        let mut counts = vec![vec![0]];
        mine.merge(&other, &mut counts, &[vec![4]]);
        assert_eq!(mine.functions.len(), 1);
        assert!(mine.functions[0].is_used);
        assert_eq!(counts, vec![vec![4]]);
    }
}
