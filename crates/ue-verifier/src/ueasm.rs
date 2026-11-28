//! Independent `ueasm` re-execution for verification.
//!
//! This is a second implementation of the `ueasm` language spec used by the
//! verifier: a different compiler and interpreter shape (IR with pre-resolved
//! targets) from the one used by the runtime (`ue_core::ueasm`). The
//! verifier's contract is: it re-executes a registered agent program against
//! the historical entity snapshot and requires the produced actions and usage
//! counters to equal the recorded event exactly. Hash equality does not
//! prove that, so the verifier must reproduce the actions bit-for-bit; any
//! divergence is an integrity error.
//!
//! Like every VM implementation, arithmetic is scalar IEEE-754 without
//! reassociation; this is one of the documented verifier limitations
//! (see [`crate::replay::limitations`]).

use ue_core::agent::{AgentAction, AgentProgram, AgentUsage};
use ue_core::error::{CoreError, CoreResult};
use ue_core::ueasm::AgentContext;

const REGISTER_MEMORY: u64 = 16 * 8;
const OUTPUT_COST_PER_ACTION: u64 = 32;
const MAX_EXACT_ENTITY_ID: f64 = 9_007_199_254_740_992.0;

#[derive(Debug, Clone, Copy, PartialEq)]
enum Cond {
    Always,
    Negative,
    NotZero,
    Positive,
    NonNegative,
    Less,
    LessOrEqual,
}

impl Cond {
    fn matches(self, v: f64) -> bool {
        match self {
            Cond::Always => true,
            Cond::Negative => v < 0.0,
            Cond::NotZero => v != 0.0,
            Cond::Positive => v > 0.0,
            Cond::NonNegative => v >= 0.0,
            Cond::Less => v < 0.0,
            Cond::LessOrEqual => v <= 0.0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Min,
    Max,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum UnOp {
    Sqrt,
    Abs,
    Neg,
}

#[derive(Debug)]
enum Op {
    Set(usize, f64),
    Arithmetic { op: BinOp, dest: usize, src: usize },
    Unary { op: UnOp, reg: usize },
    Jump { cond: Cond, reg: usize, target: usize },
    Impulse { id_reg: usize, dv: [usize; 3] },
    Message(String),
    Halt,
}

fn reg(tok: &str) -> Option<usize> {
    let digits = tok.strip_prefix('r')?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) || digits.len() > 2 {
        return None;
    }
    let n: usize = digits.parse().ok()?;
    (n < 16).then_some(n)
}

fn parse_float(tok: &str) -> Option<f64> {
    tok.parse().ok().filter(|v: &f64| v.is_finite())
}

fn parse_msg(line: &str) -> CoreResult<Op> {
    let body = line
        .trim_start()
        .strip_prefix("msg")
        .and_then(|rest| rest.trim_start().strip_prefix('"'))
        .ok_or_else(|| CoreError::validation("msg: expected a quoted string"))?;
    let text = body.strip_suffix('"').ok_or_else(|| CoreError::validation("msg: unterminated string"))?;
    if text.is_empty() && !body.ends_with('"') {
        return Err(CoreError::validation("msg: unterminated string"));
    }
    if text.bytes().any(|b| !(0x20..=0x7e).contains(&b)) {
        return Err(CoreError::validation("msg: only printable ASCII is allowed"));
    }
    Ok(Op::Message(text.to_string()))
}

fn compile(program: &AgentProgram) -> CoreResult<Vec<(String, Op)>> {
    let mut ops: Vec<(String, Op)> = Vec::new();
    let mut labels = std::collections::HashMap::new();
    let mut jumps: Vec<(usize, String, Cond, usize)> = Vec::new();

    for raw in program.source.split('\n') {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(name) = line.strip_suffix(':') {
            let name = name.trim();
            if !name.is_empty()
                && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            {
                labels.entry(name.to_string()).or_insert(ops.len());
                continue;
            }
        }
        let mut it = line.split_whitespace();
        let head = it.next().unwrap_or_default();
        let op = match head {
            "set" => {
                let r = it.next().and_then(reg).ok_or_else(|| CoreError::validation("set: bad register"))?;
                let v = it.next().ok_or_else(|| CoreError::validation("set: missing value"))?;
                if it.next().is_some() {
                    return Err(CoreError::validation("set: too many operands"));
                }
                Op::Set(r, parse_float(v).ok_or_else(|| CoreError::validation("set: bad number"))?)
            }
            "add" | "sub" | "mul" | "div" | "min" | "max" => {
                let dest = it.next().and_then(reg).ok_or_else(|| CoreError::validation("arith: bad dest"))?;
                let src = it.next().and_then(reg).ok_or_else(|| CoreError::validation("arith: bad src"))?;
                if it.next().is_some() {
                    return Err(CoreError::validation("arith: too many operands"));
                }
                Op::Arithmetic {
                    op: match head {
                        "add" => BinOp::Add,
                        "sub" => BinOp::Sub,
                        "mul" => BinOp::Mul,
                        "div" => BinOp::Div,
                        "min" => BinOp::Min,
                        _ => BinOp::Max,
                    },
                    dest,
                    src,
                }
            }
            "sqrt" | "abs" | "neg" => {
                let r = it.next().and_then(reg).ok_or_else(|| CoreError::validation("unary: bad register"))?;
                if it.next().is_some() {
                    return Err(CoreError::validation("unary: too many operands"));
                }
                Op::Unary {
                    op: match head {
                        "sqrt" => UnOp::Sqrt,
                        "abs" => UnOp::Abs,
                        _ => UnOp::Neg,
                    },
                    reg: r,
                }
            }
            "jmp" | "jz" | "jnz" | "jlt" | "jle" | "jgt" | "jge" => {
                let label = it.next().ok_or_else(|| CoreError::validation("jump: missing label"))?;
                let (cond, r) = if head == "jmp" {
                    (Cond::Always, 0usize)
                } else {
                    let r = it.next().and_then(reg).ok_or_else(|| CoreError::validation("jump: bad register"))?;
                    if it.next().is_some() {
                        return Err(CoreError::validation("jump: too many operands"));
                    }
                    let cond = match head {
                        "jz" => Cond::Negative,
                        "jnz" => Cond::NotZero,
                        "jlt" => Cond::Less,
                        "jle" => Cond::LessOrEqual,
                        "jgt" => Cond::Positive,
                        _ => Cond::NonNegative,
                    };
                    (cond, r)
                };
                jumps.push((ops.len(), label.to_string(), cond, r));
                Op::Halt
            }
            "impulse" => {
                let id = it.next().and_then(reg).ok_or_else(|| CoreError::validation("impulse: bad id"))?;
                let dv = [
                    it.next().and_then(reg).ok_or_else(|| CoreError::validation("impulse: bad dx"))?,
                    it.next().and_then(reg).ok_or_else(|| CoreError::validation("impulse: bad dy"))?,
                    it.next().and_then(reg).ok_or_else(|| CoreError::validation("impulse: bad dz"))?,
                ];
                if it.next().is_some() {
                    return Err(CoreError::validation("impulse: too many operands"));
                }
                Op::Impulse { id_reg: id, dv }
            }
            "msg" => parse_msg(line)?,
            "halt" => Op::Halt,
            other => return Err(CoreError::validation(format!("unknown instruction '{other}'"))),
        };
        ops.push((String::new(), op));
    }

    let mut out = Vec::with_capacity(ops.len());
    for (name, op) in ops {
        out.push((name, op));
    }
    for (index, label, cond, r) in jumps {
        let target = labels.get(label.as_str()).copied().ok_or_else(|| {
            CoreError::validation(format!("jump target '{label}' is not defined"))
        })?;
        out[index].1 = Op::Jump { cond, reg: r, target };
    }
    Ok(out)
}

/// Re-execute `program` and return the exact action list and usage counters
/// the producer must have recorded. Distinct from the runtime interpreter in
/// [`ue_core::ueasm`]; see the module docs.
pub fn execute(program: &AgentProgram, ctx: &AgentContext) -> CoreResult<(Vec<AgentAction>, AgentUsage)> {
    let body = compile(program)?;
    let mut regs = [0.0f64; 16];
    regs[0] = ctx.step_index as f64;
    regs[1] = ctx.entity_count as f64;
    regs[2] = ctx.entity_id as f64;
    regs[3..6].copy_from_slice(&ctx.position);
    regs[6..9].copy_from_slice(&ctx.velocity);
    regs[9] = ctx.mass;
    regs[10] = ctx.charge;
    if ctx.entity_id as f64 > MAX_EXACT_ENTITY_ID {
        return Err(CoreError::capacity("agent context entity id is not representable"));
    }

    let mut actions = Vec::new();
    let mut instructions = 0u64;
    let mut output_bytes = 0u64;
    let mut pc = 0usize;
    while let Some((_, op)) = body.get(pc) {
        instructions += 1;
        if instructions > program.budget.max_instructions {
            return Err(CoreError::capacity("instruction budget exceeded"));
        }
        match op {
            Op::Set(r, v) => regs[*r] = *v,
            Op::Arithmetic { op, dest, src } => {
                let a = regs[*dest];
                let b = regs[*src];
                regs[*dest] = match op {
                    BinOp::Add => a + b,
                    BinOp::Sub => a - b,
                    BinOp::Mul => a * b,
                    BinOp::Div => a / b,
                    BinOp::Min => a.min(b),
                    BinOp::Max => a.max(b),
                };
            }
            Op::Unary { op, reg } => {
                let v = regs[*reg];
                regs[*reg] = match op {
                    UnOp::Sqrt => v.sqrt(),
                    UnOp::Abs => v.abs(),
                    UnOp::Neg => -v,
                };
            }
            Op::Jump { cond, reg, target } => {
                if cond.matches(regs[*reg]) {
                    if *target >= body.len() {
                        return Err(CoreError::integrity("jump target out of range"));
                    }
                    pc = *target;
                    continue;
                }
            }
            Op::Impulse { id_reg, dv } => {
                if regs[*id_reg] != ctx.entity_id as f64 {
                    return Err(CoreError::integrity("agent impulse target is not its own entity"));
                }
                let delta = [regs[dv[0]], regs[dv[1]], regs[dv[2]]];
                if !delta.iter().all(|v| v.is_finite()) {
                    return Err(CoreError::validation("agent impulse vector is not finite"));
                }
                output_bytes = output_bytes.saturating_add(OUTPUT_COST_PER_ACTION);
                actions.push(AgentAction::Impulse {
                    id: ctx.entity_id,
                    delta_velocity: delta,
                });
            }
            Op::Message(text) => {
                output_bytes = output_bytes.saturating_add(OUTPUT_COST_PER_ACTION + text.len() as u64);
            }
            Op::Halt => break,
        }
        pc += 1;
    }

    let usage = AgentUsage {
        instructions,
        memory_bytes: REGISTER_MEMORY,
        output_bytes,
    };
    if output_bytes > program.budget.max_output_bytes
        || usage.instructions > program.budget.max_instructions
    {
        return Err(CoreError::capacity("agent budget exceeded"));
    }
    Ok((actions, usage))
}

/// Re-execute and compare with recorded outputs; returns the error callers
/// surface as verification failure.
pub fn matches_recorded(
    program: &AgentProgram,
    ctx: &AgentContext,
    recorded_actions: &[AgentAction],
    recorded_usage: &AgentUsage,
) -> CoreResult<()> {
    let (actions, usage) = execute(program, ctx)?;
    if actions != recorded_actions {
        return Err(CoreError::integrity(format!(
            "agent actions do not match the re-executed program output (recorded {} actions, re-executed {})",
            recorded_actions.len(),
            actions.len()
        )));
    }
    if usage != *recorded_usage {
        return Err(CoreError::integrity(format!(
            "agent usage mismatch: recorded {:?}, re-executed {:?}",
            recorded_usage, usage
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ue_core::agent::AgentBudget;

    fn program(source: &str) -> AgentProgram {
        AgentProgram {
            schema_version: 1,
            name: "v".to_string(),
            source: source.to_string(),
            budget: AgentBudget {
                max_instructions: 1000,
                max_memory_bytes: 1024,
                max_output_bytes: 1024,
            },
        }
    }

    fn ctx(id: u64) -> AgentContext {
        AgentContext {
            agent_id: "a".to_string(),
            entity_id: id,
            step_index: 0,
            entity_count: 0,
            position: [0.0, 0.0, 0.0],
            velocity: [0.0, 0.0, 0.0],
            mass: 1.0,
            charge: 0.0,
        }
    }

    #[test]
    fn executes_impulse_with_expected_usage() {
        let (actions, usage) = execute(&program("set r2 5\nimpulse r2 r6 r7 r11\nhalt"), &ctx(5)).unwrap();
        assert_eq!(actions, vec![AgentAction::Impulse { id: 5, delta_velocity: [0.0, 0.0, 0.0] }]);
        assert_eq!(usage.instructions, 3);
        assert_eq!(usage.output_bytes, OUTPUT_COST_PER_ACTION);
    }

    #[test]
    fn matches_recorded_fails_on_tampered_output() {
        let program = program("set r2 5\nimpulse r2 r6 r7 r11\nhalt");
        let (actions, usage) = execute(&program, &ctx(5)).unwrap();
        let mut tampered = actions;
        if let AgentAction::Impulse { delta_velocity, .. } = &mut tampered[0] {
            delta_velocity[0] = 1.0;
        }
        assert!(matches_recorded(&program, &ctx(5), &tampered, &usage).is_err());
    }
}
