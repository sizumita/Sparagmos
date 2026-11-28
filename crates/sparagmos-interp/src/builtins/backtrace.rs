//! Backtrace capture values for the backtrace builtins.



use super::*;
use crate::interp::Frame;
use crate::ir::Program;
use crate::value::Value;


/// A `std::backtrace::Backtrace` value: the capture status
/// (`std::backtrace::BacktraceStatus`'s discriminant:
/// unsupported 0, disabled 1, captured 2), for a captured
/// backtrace its rendered trace -- the interpreter's own
/// call stack, innermost frame first, in std's short format --
/// and the captured frames themselves as model values (see
/// `frame_value`), which `Backtrace::frames` serves.
/// Whether capture happens follows the environment std
/// itself consults: `RUST_LIB_BACKTRACE` when set (`0`
/// disables, anything else enables), else `RUST_BACKTRACE`
/// (unset or `0` disables); `full` in either selects the
/// full style. A forced capture always captures.
pub(super) fn backtrace_value(program: &Program, frames: &[Frame], force: bool) -> Value {
    let (status, full) = backtrace_capture_decision(force);
    let mut frame_values: Vec<Value> = Vec::new();
    let text = if status == 2 {
        let mut out = String::from("stack backtrace:\n");
        for (i, frame) in frames.iter().rev().enumerate() {
            out.push_str(&format!("   {i}: {}\n", frame.func));
            frame_values.push(frame_value(program, frame));
        }
        if !full {
            out.push_str(
                "note: Some details are omitted, run with `RUST_BACKTRACE=full` for a verbose backtrace.",
            );
        }
        out
    } else {
        String::new()
    };
    Value::Enum {
        variant: 0,
        fields: vec![
            Value::Uint(u128::from(status)),
            Value::Str(text),
            Value::Tuple(frame_values),
        ],
    }
}

/// One captured frame as a model value: the function name and
/// the source position the frame is suspended at (file, line,
/// column; empty file and zero line/column when the position
/// is unknown) -- the data `Backtrace::frames` and a frame's
/// `Debug` rendering read (see `backtrace_frame_debug`).
fn frame_value(program: &Program, frame: &Frame) -> Value {
    let (file, line, col) = frame_position(program, frame).unwrap_or_default();
    Value::Tuple(vec![
        Value::Str(frame.func.clone()),
        Value::Str(file),
        Value::Uint(u128::from(line)),
        Value::Uint(u128::from(col)),
    ])
}

/// The source position a frame is suspended at, as
/// `(file, line, column)`: the position of the statement it is
/// about to execute, or of its block's terminator when the
/// statement index is past the block's statements (a caller
/// frame suspended at its call). `None` when the body's source
/// lines do not know the position. The same reading the
/// debugger interface makes of a frame (see
/// `debug::session::frame_position`).
fn frame_position(program: &Program, frame: &Frame) -> Option<(String, u32, u32)> {
    let body = program.get(&frame.func)?;
    let (block, stmt) = frame.current_block_stmt();
    let lines = body.source_lines.get(block)?;
    let pos = if stmt < lines.statements.len() {
        lines.statements[stmt]
    } else {
        lines.terminator
    };
    if !pos.is_known() {
        return None;
    }
    let file = program.source_files.get(pos.file as usize)?.clone();
    Some((file, pos.line, pos.col))
}

/// The captured frame values recorded in a `Backtrace` value
/// (see `backtrace_value`); empty for a backtrace that was not
/// captured and for any other shape.
pub(super) fn backtrace_frame_values(value: &Value) -> Vec<Value> {
    let fields = match value {
        Value::Enum { fields, .. } | Value::Tuple(fields) => fields,
        _ => return Vec::new(),
    };
    match fields.get(2) {
        Some(Value::Tuple(frames)) => frames.clone(),
        _ => Vec::new(),
    }
}

/// The `Debug` text of one captured frame value (see
/// `frame_value`): std's `BacktraceFrame` `Debug` is a debug
/// list of the frame's symbols, and a symbol's `Debug` is
/// `{ fn: "name", file: "file", line: N }` with the file and
/// line parts present only when known. The model records one
/// symbol per frame.
pub(super) fn backtrace_frame_debug(value: &Value, options: &FmtOptions, indent: usize) -> String {
    let Value::Tuple(fields) = value else {
        return "[]".to_string();
    };
    let name = match fields.first() {
        Some(Value::Str(name)) => name.as_str(),
        _ => "<unknown>",
    };
    let file = match fields.get(1) {
        Some(Value::Str(file)) if !file.is_empty() => Some(file.as_str()),
        _ => None,
    };
    let line = match fields.get(2) {
        Some(Value::Uint(line)) if *line != 0 => Some(*line),
        _ => None,
    };
    let mut symbol = String::from("{ fn: \"");
    symbol.push_str(name);
    symbol.push('"');
    if let Some(file) = file {
        symbol.push_str(&format!(", file: {file:?}"));
    }
    if let Some(line) = line {
        symbol.push_str(&format!(", line: {line}"));
    }
    symbol.push_str(" }");
    if options.alternate() {
        let pad = " ".repeat(indent + 4);
        format!("[\n{pad}{symbol},\n{}]", " ".repeat(indent))
    } else {
        format!("[{symbol}]")
    }
}

/// The `(status, full)` a capture with the given force flag
/// settles on (see `backtrace_value`).
fn backtrace_capture_decision(force: bool) -> (u32, bool) {
    if force {
        let full = std::env::var("RUST_BACKTRACE")
            .map(|v| v == "full")
            .unwrap_or(false);
        return (2, full);
    }
    if let Ok(lib) = std::env::var("RUST_LIB_BACKTRACE") {
        if lib == "0" {
            return (1, false);
        }
        let full = lib == "full"
            || std::env::var("RUST_BACKTRACE")
                .map(|v| v == "full")
                .unwrap_or(false);
        return (2, full);
    }
    match std::env::var("RUST_BACKTRACE") {
        Ok(v) if v == "0" => (1, false),
        Ok(v) => (2, v == "full"),
        Err(_) => (1, false),
    }
}

/// The capture status recorded in a `Backtrace` value (see
/// `backtrace_value`); `None` for any other shape.
pub(super) fn backtrace_status_of(value: &Value) -> Option<u32> {
    let fields = match value {
        Value::Enum { fields, .. } | Value::Tuple(fields) => fields,
        _ => return None,
    };
    match fields.first() {
        Some(Value::Uint(status)) => Some(*status as u32),
        Some(Value::Int(status)) => Some(*status as u32),
        _ => None,
    }
}

/// The text a `Backtrace` value's `Display` / `Debug`
/// produce: the disabled and unsupported markers, or the
/// rendered trace recorded at capture.
pub(super) fn backtrace_display(value: &Value) -> String {
    match backtrace_status_of(value) {
        Some(2) => match value {
            Value::Enum { fields, .. } | Value::Tuple(fields) => {
                match fields.get(1) {
                    Some(Value::Str(text)) => text.clone(),
                    _ => String::new(),
                }
            }
            _ => String::new(),
        },
        Some(1) => "disabled backtrace".to_string(),
        _ => "unsupported backtrace".to_string(),
    }
}

/// Registration fragment of the builtin name registry: the backtrace surface.
///
/// One contiguous slice of the table that [`lookup`] chains in
/// registry order; the fragment lives with the family that serves
/// these builtins, so a new name is registered here, in the
/// family's own module, and nowhere else.
///
/// [`lookup`]: super::lookup
pub(crate) fn backtrace_lookup(canonical: &str) -> Option<Builtin> {
    Some(match canonical {
        "std::backtrace::Backtrace::capture" => Builtin::BacktraceCapture,
        "std::backtrace::Backtrace::force_capture" => {
            Builtin::BacktraceForceCapture
        }
        "std::backtrace::Backtrace::status" => Builtin::BacktraceStatus,
        "std::backtrace::Backtrace::frames" => Builtin::BacktraceFrames,
        _ => return None,
    })
}
