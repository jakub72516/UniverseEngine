//! `ueasm`: the deterministic, bounded, sandboxed agent-program interpreter.
//!
//! Programs are textual assembly, not native code. The interpreter has no
//! host access: inputs arrive only as an [`AgentContext`] (step index, entity
//! counts, and the agent's own entity snapshot), and outputs are
//! [`AgentAction`]s restricted to that entity. Every step is counted against
//! the program budget and the world limits, so a runaway loop terminates
//! deterministically instead of stalling.
//!
//! # Language
//!
//! ```text
//! # comment
//! set r0 1.5          # r0 = 1.5          (registers r0..r15, IEEE-754 doubles)
//! copy r1 r0          # r1 = r0
//! add/sub/mul/div r2 r1   # r2 = r2 op r1
//! sqrt/abs/neg r0     # r0 = f(r0)
//! min/max r0 r1       # r0 = min(r0, r1) or max
//! jz r0 label         # jump if r0 < 0; also jnz, jlt, jle, jgt, jge
//! jmp label
//! impulse r2 r6 r7    # impulse context.entity_id by (r6, r7, r0..=?) —
//! msg "text"          # append an output message
//! halt
//! label:
//! ```
//!
//! * Arithmetic is scalar IEEE-754 without reassociation, so results are
//!   platform independent.
//! * An agent may only impulse its registered entity; its velocity register
//!   (r2) is initialized to that entity's id, and `impulse` requires the id
//!   register to equal the registered entity id.
//! * Output budget counts a fixed per-action cost (32 bytes) plus message
//!   text. Register memory is 16 * 8 = 128 bytes.

use crate::agent::{AgentAction, AgentProgram, AgentUsage};
use crate::error::{CoreError, CoreResult};

pub const UEASM_SCHEMA_VERSION: u32 = 1;
pub const MAX_EXACT_ENTITY_ID: f64 = 9_007_199_254_740_992.0;
const REGISTER_MEMORY: u64 = 16 * 8;
const MAX_MESSAGE_BYTES: usize = 1024;
const OUTPUT_COST_PER_ACTION: u64 = 32;

/// What the VM can read at the start of a run. Mirrors the fields the
/// context registers expose to programs (r0..r15).
#[derive(Debug, Clone, PartialEq)]
pub struct AgentContext {
    pub agent_id: String,
    pub entity_id: u64,
    pub step_index: u64,
    pub entity_count: u64,
    pub position: [f64; 3],
    pub velocity: [f64; 3],
    pub mass: f64,
    pub charge: f64,
}

/// The complete output of one VM execution. `usage` is what the coordinator
/// records in the authoritative event; the independent verifier re-executes
/// the same program and requires the usage and actions to match exactly.
#[derive(Debug, Clone, PartialEq)]
pub struct AgentRun {
    pub actions: Vec<AgentAction>,
    pub usage: AgentUsage,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum JumpKind {
    Always,
    Neg,
    NotZero,
    Positive,
    NonNeg,
    Less,
    LessOrEqual,
}

impl JumpKind {
    fn is(self, value: f64) -> bool {
        match self {
            JumpKind::Always => true,
            JumpKind::Neg => value < 0.0,
            JumpKind::NotZero => value != 0.0,
            JumpKind::Positive => value > 0.0,
            JumpKind::NonNeg => value >= 0.0,
            JumpKind::Less => value < 0.0,
            JumpKind::LessOrEqual => value <= 0.0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ArithOp {
    Add,
    Sub,
    Mul,
    Div,
    Min,
    Max,
}

#[derive(Debug)]
enum Instr {
    Set(u8, f64),
    Copy(u8, u8),
    Arith { op: ArithOp, rd: u8, rs: u8 },
    Sqrt(u8),
    Abs(u8),
    Neg(u8),
    Jump { kind: JumpKind, reg: u8, target: usize },
    Impulse { id_reg: u8, dv: [u8; 3] },
    Message(String),
    Halt,
}

pub struct Program {
    body: Vec<Instr>,
}

fn reg(name: &str) -> CoreResult<u8> {
    let Some(rest) = name.strip_prefix('r') else {
        return Err(CoreError::validation(format!("expected register r0..r15, got '{name}'")));
    };
    if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit()) || rest.len() > 2 {
        return Err(CoreError::validation(format!("expected register r0..r15, got '{name}'")));
    }
    let n: u8 = rest.parse().map_err(|_| CoreError::validation("register index is too large"))?;
    if n >= 16 {
        return Err(CoreError::validation(format!("register {name} is out of range")));
    }
    Ok(n)
}

fn parse_float(token: &str, where_: &str) -> CoreResult<f64> {
    token
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite())
        .ok_or_else(|| CoreError::validation(format!("invalid number in {where_}: '{token}'")))
}

fn parse_program(program: &AgentProgram) -> CoreResult<Program> {
    let mut body: Vec<Instr> = Vec::new();
    let mut labels: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    let mut pending_jumps: Vec<(usize, String, JumpKind, u8)> = Vec::new();
    for (lineno, raw) in program.source.split('\n').enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(label) = line.strip_suffix(':') {
            if !label.is_empty()
                && label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            {
                labels.entry(label.trim()).or_insert(body.len());
                continue;
            }
        }
        let where_ = format!("line {}", lineno + 1);
        let mut parts = line.split_whitespace();
        let op = parts.next().unwrap_or_default();
        let instr = match op {
            "set" => {
                let mut iter = parts;
                let r = iter.next().ok_or_else(|| CoreError::validation("set: missing register"))?;
                let r = reg(r)?;
                let v = iter
                    .next()
                    .ok_or_else(|| CoreError::validation("set: missing value"))?;
                if iter.next().is_some() {
                    return Err(CoreError::validation("set: too many operands"));
                }
                Instr::Set(r, parse_float(v, &where_)?)
            }
            "copy" => {
                let rd = parts.next().ok_or_else(|| CoreError::validation("copy: missing register"))?;
                let rs = parts.next().ok_or_else(|| CoreError::validation("copy: missing register"))?;
                if parts.next().is_some() {
                    return Err(CoreError::validation("copy: too many operands"));
                }
                Instr::Copy(reg(rd)?, reg(rs)?)
            }
            "add" | "sub" | "mul" | "div" | "min" | "max" => {
                let rd = parts.next().ok_or_else(|| CoreError::validation(format!("{op}: missing register")))?;
                let rs = parts.next().ok_or_else(|| CoreError::validation(format!("{op}: missing register")))?;
                if parts.next().is_some() {
                    return Err(CoreError::validation(format!("{op}: too many operands")));
                }
                let op = match op {
                    "add" => ArithOp::Add,
                    "sub" => ArithOp::Sub,
                    "mul" => ArithOp::Mul,
                    "div" => ArithOp::Div,
                    "min" => ArithOp::Min,
                    _ => ArithOp::Max,
                };
                Instr::Arith {
                    op,
                    rd: reg(rd)?,
                    rs: reg(rs)?,
                }
            }
            "sqrt" | "abs" | "neg" => {
                let r = parts.next().ok_or_else(|| CoreError::validation(format!("{op}: missing register")))?;
                if parts.next().is_some() {
                    return Err(CoreError::validation(format!("{op}: too many operands")));
                }
                match op {
                    "sqrt" => Instr::Sqrt(reg(r)?),
                    "abs" => Instr::Abs(reg(r)?),
                    _ => Instr::Neg(reg(r)?),
                }
            }
            "jmp" | "jz" | "jnz" | "jlt" | "jle" | "jgt" | "jge" => {
                let target = parts.next().ok_or_else(|| CoreError::validation(format!("{op}: missing label")))?;
                if op == "jmp" {
                    if parts.next().is_some() {
                        return Err(CoreError::validation("jmp: too many operands"));
                    }
                    pending_jumps.push((
                        body.len(),
                        String::from(target),
                        JumpKind::Always,
                        0,
                    ));
                } else {
                    let reg_name = parts.next().ok_or_else(|| CoreError::validation(format!("{op}: missing register")))?;
                    if parts.next().is_some() {
                        return Err(CoreError::validation(format!("{op}: too many operands")));
                    }
                    let kind = match op {
                        "jz" => JumpKind::Neg,
                        "jnz" => JumpKind::NotZero,
                        "jlt" => JumpKind::Less,
                        "jle" => JumpKind::LessOrEqual,
                        "jgt" => JumpKind::Positive,
                        _ => JumpKind::NonNeg,
                    };
                    pending_jumps.push((body.len(), String::from(target), kind, reg(reg_name)?));
                }
                // Placeholder to keep `body` aligned; real jump instructions
                // are patched below.
                body.push(Instr::Halt);
                continue;
            }
            "impulse" => {
                let id = parts.next().ok_or_else(|| CoreError::validation("impulse: missing id register"))?;
                let dv = [
                    parts.next().ok_or_else(|| CoreError::validation("impulse: missing dx"))?,
                    parts.next().ok_or_else(|| CoreError::validation("impulse: missing dy"))?,
                    parts.next().ok_or_else(|| CoreError::validation("impulse: missing dz"))?,
                ];
                if parts.next().is_some() {
                    return Err(CoreError::validation("impulse: too many operands"));
                }
                Instr::Impulse {
                    id_reg: reg(id)?,
                    dv: [reg(&dv[0])?, reg(&dv[1])?, reg(&dv[2])?],
                }
            }
            "msg" => {
                let quoted = line
                    .strip_prefix("msg ")
                    .ok_or_else(|| CoreError::validation("msg: missing quoted text"))?
                    .trim_start();
                let text = parse_message_literal(quoted)?;
                Instr::Message(text)
            }
            "halt" => Instr::Halt,
            other => return Err(CoreError::validation(format!("unknown instruction '{other}' in {where_}"))),
        };
        body.push(instr);
    }
    // Patch jump instructions now that every label index is known.
    for (index, name, kind, reg) in pending_jumps {
        let target = *labels.get(name.as_str()).ok_or_else(|| {
            CoreError::validation(format!("jump target '{name}' is not defined"))
        })?;
        match &mut body[index] {
            Instr::Halt => {
                body[index] = Instr::Jump { kind, reg, target };
            }
            _ => unreachable!("jump placeholder must be a Halt"),
        }
    }
    Ok(Program { body })
}
fn parse_message_literal(quoted: &str) -> CoreResult<String> {
    let text = quoted
        .strip_prefix('"')
        .ok_or_else(|| CoreError::validation("msg: expected a quoted string starting with '\"'"))?;
    let text = text
        .strip_suffix('"')
        .ok_or_else(|| CoreError::validation("msg: unterminated quoted string"))?;
    if text.len() > MAX_MESSAGE_BYTES {
        return Err(CoreError::capacity("msg: text exceeds the output budget"));
    }
    if text.bytes().any(|b| !(0x20..=0x7e).contains(&b)) {
        return Err(CoreError::validation("msg: only printable ASCII is allowed"));
    }
    if text.contains('"') {
        return Err(CoreError::validation("msg: text may not contain '\"'"));
    }
    Ok(text.to_string())
}

pub fn run_agent(program: &AgentProgram, context: &AgentContext) -> CoreResult<AgentRun> {
    program.validate(&crate::limits::Limits::default())?;
    let parsed = parse_program(program)?;
    let mut regs = [0.0f64; 16];
    regs[0] = context.step_index as f64;
    regs[1] = context.entity_count as f64;
    regs[2] = context.entity_id as f64;
    regs[3..6].copy_from_slice(&context.position);
    regs[6..9].copy_from_slice(&context.velocity);
    regs[9] = context.mass;
    regs[10] = context.charge;
    if context.entity_id as f64 > MAX_EXACT_ENTITY_ID {
        return Err(CoreError::capacity("agent context entity id is not representable"));
    }

    let mut actions = Vec::new();
    let mut messages: u64 = 0;
    let mut instructions: u64 = 0;
    let mut pc: usize = 0;
    loop {
        let Some(instr) = parsed.body.get(pc) else {
            break;
        };
        instructions += 1;
        if instructions > program.budget.max_instructions {
            return Err(CoreError::capacity("instruction budget exceeded"));
        }
        match instr {
            Instr::Set(r, v) => regs[*r as usize] = *v,
            Instr::Copy(rd, rs) => regs[*rd as usize] = regs[*rs as usize],
            Instr::Arith { op, rd, rs } => {
                let a = regs[*rd as usize];
                let b = regs[*rs as usize];
                regs[*rd as usize] = match op {
                    ArithOp::Add => a + b,
                    ArithOp::Sub => a - b,
                    ArithOp::Mul => a * b,
                    ArithOp::Div => a / b,
                    ArithOp::Min => a.min(b),
                    ArithOp::Max => a.max(b),
                };
            }
            Instr::Sqrt(r) => {
                let v = regs[*r as usize];
                regs[*r as usize] = if v < 0.0 { f64::NAN } else { v.sqrt() };
            }
            Instr::Abs(r) => {
                regs[*r as usize] = regs[*r as usize].abs();
            }
            Instr::Neg(r) => {
                regs[*r as usize] = -regs[*r as usize];
            }
            Instr::Jump { kind, reg, target } => {
                if kind.is(regs[*reg as usize]) {
                    if *target >= parsed.body.len() {
                        return Err(CoreError::integrity("jump target out of range"));
                    }
                    pc = *target;
                    continue;
                }
            }
            Instr::Impulse { id_reg, dv } => {
                let id = regs[*id_reg as usize];
                if id != context.entity_id as f64 {
                    return Err(CoreError::integrity("agent impulse target is not its own entity"));
                }
                let delta = [regs[dv[0] as usize], regs[dv[1] as usize], regs[dv[2] as usize]];
                if !delta.iter().all(|v| v.is_finite()) {
                    return Err(CoreError::validation("agent impulse vector is not finite"));
                }
                messages = messages.saturating_add(OUTPUT_COST_PER_ACTION);
                actions.push(AgentAction::Impulse {
                    id: context.entity_id,
                    delta_velocity: delta,
                });
            }
            Instr::Message(text) => {
                messages = messages.saturating_add(OUTPUT_COST_PER_ACTION + text.len() as u64);
            }
            Instr::Halt => break,
        }
        pc += 1;
    }

    let usage = AgentUsage {
        instructions,
        memory_bytes: REGISTER_MEMORY,
        output_bytes: messages,
    };
    if usage.instructions > program.budget.max_instructions {
        return Err(CoreError::capacity("instruction budget exceeded"));
    }
    Ok(AgentRun { actions, usage })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn program(source: &str) -> AgentProgram {
        AgentProgram {
            schema_version: UEASM_SCHEMA_VERSION,
            name: "test".to_string(),
            source: source.to_string(),
            budget: crate::agent::AgentBudget {
                max_instructions: 1000,
                max_memory_bytes: 1024,
                max_output_bytes: 1024,
            },
        }
    }

    fn context(id: u64) -> AgentContext {
        AgentContext {
            agent_id: "a1".to_string(),
            entity_id: id,
            step_index: 7,
            entity_count: 10,
            position: [1.0, 2.0, 0.0],
            velocity: [0.5, 0.5, 0.0],
            mass: 1.5,
            charge: 2.0,
        }
    }

    #[test]
    fn impulse_on_own_entity_records_exact_usage() {
        let p = program("set r2 42\nimpulse r2 r6 r7 r11\n");
        let run = run_agent(&p, &context(42)).unwrap();
        assert_eq!(run.actions.len(), 1);
        assert_eq!(run.usage.instructions, 2);
        assert_eq!(run.usage.output_bytes, OUTPUT_COST_PER_ACTION);
    }

    #[test]
    fn impulse_on_other_entity_is_rejected() {
        let p = program("set r2 43\nimpulse r2 r6 r7 r11\n");
        assert!(run_agent(&p, &context(42)).is_err());
    }

    #[test]
    fn loop_terminates_at_instruction_budget() {
        let mut p = program("loop:\njmp loop\n");
        p.budget.max_instructions = 100;
        let err = run_agent(&p, &context(1)).unwrap_err();
        assert!(err.to_string().contains("instruction budget"));
    }

    #[test]
    fn unknown_instruction_is_a_parse_error() {
        assert!(run_agent(&program("bogus r0\n"), &context(1)).is_err());
    }
}
