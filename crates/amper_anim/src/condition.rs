//! Typed postfix expressions compiled once when the graph is loaded.

use amper_client_core::{Error, IdMap};
use serde::Deserialize;

#[derive(Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Kind {
    F32,
    Bool,
    Foot,
}

impl Kind {
    /// The kind as a graph file declares it.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::F32 => "f32",
            Self::Bool => "bool",
            Self::Foot => "foot",
        }
    }

    /// What a value of this kind is, for an error.
    fn value(self) -> &'static str {
        match self {
            Self::F32 => "a number",
            Self::Bool => "true or false",
            Self::Foot => "a foot",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Op {
    Param(usize),
    Value(f32),
    Abs,
    Negate,
    Not,
    Or,
    And,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

pub(crate) struct Condition(Vec<Op>);

impl Condition {
    pub(crate) fn heap_bytes(&self) -> usize {
        amper_client_core::vec_bytes(&self.0)
    }

    pub(crate) fn compile(text: &str, params: &IdMap<String, Kind>) -> Result<Self, Error> {
        let mut parser = Parser {
            text,
            params,
            ops: Vec::new(),
            depth: 0,
        };
        let kind = parser.expression(0)?;
        let rest = parser.text.trim();
        if !rest.is_empty() {
            return Err(format!("unexpected {rest:?} after the condition").into());
        }
        if kind != Kind::Bool {
            return Err(format!("it gives {}, not true or false", kind.value()).into());
        }
        if parser.ops.len() > 64 {
            return Err("it has more than 64 operations".into());
        }
        Ok(Self(parser.ops))
    }

    pub(crate) fn test(&self, params: &[f32]) -> bool {
        let mut stack = [0.0; 64];
        let mut len = 0;
        for &op in &self.0 {
            match op {
                Op::Param(i) => {
                    stack[len] = params[i];
                    len += 1;
                }
                Op::Value(value) => {
                    stack[len] = value;
                    len += 1;
                }
                Op::Abs => stack[len - 1] = stack[len - 1].abs(),
                Op::Negate => stack[len - 1] = -stack[len - 1],
                Op::Not => stack[len - 1] = (stack[len - 1] == 0.0) as u8 as f32,
                binary => {
                    len -= 1;
                    let a = stack[len - 1];
                    let b = stack[len];
                    stack[len - 1] = match binary {
                        Op::Or => a != 0.0 || b != 0.0,
                        Op::And => a != 0.0 && b != 0.0,
                        Op::Eq => a == b,
                        Op::Ne => a != b,
                        Op::Lt => a < b,
                        Op::Le => a <= b,
                        Op::Gt => a > b,
                        Op::Ge => a >= b,
                        _ => unreachable!(),
                    } as u8 as f32;
                }
            }
        }
        stack[0] != 0.0
    }
}

struct Parser<'a> {
    text: &'a str,
    params: &'a IdMap<String, Kind>,
    ops: Vec<Op>,
    depth: usize,
}

impl Parser<'_> {
    fn take(&mut self, token: &str) -> bool {
        self.text = self.text.trim_start();
        if let Some(rest) = self.text.strip_prefix(token) {
            self.text = rest;
            true
        } else {
            false
        }
    }

    fn expression(&mut self, precedence: u8) -> Result<Kind, Error> {
        self.depth += 1;
        if self.depth > 32 {
            return Err("it nests more than 32 levels deep".into());
        }
        let mut left = self.atom()?;
        loop {
            let operators = [
                ("||", 1, Op::Or),
                ("&&", 2, Op::And),
                ("==", 3, Op::Eq),
                ("!=", 3, Op::Ne),
                ("<=", 4, Op::Le),
                (">=", 4, Op::Ge),
                ("<", 4, Op::Lt),
                (">", 4, Op::Gt),
            ];
            let Some((token, rank, op)) = operators
                .into_iter()
                .find(|(token, rank, _)| *rank >= precedence && self.take(token))
            else {
                break;
            };
            let right = self.expression(rank + 1)?;
            let expected = match op {
                Op::Or | Op::And => Kind::Bool,
                Op::Eq | Op::Ne => left,
                _ => Kind::F32,
            };
            if left != expected || right != expected {
                return Err(match op {
                    Op::Eq | Op::Ne => format!(
                        "{token:?} needs the same kind on each side, not {} and {}",
                        left.value(),
                        right.value()
                    ),
                    _ => format!("{token:?} needs {} on each side", expected.value()),
                }
                .into());
            }
            self.ops.push(op);
            left = Kind::Bool;
        }
        self.depth -= 1;
        Ok(left)
    }

    fn atom(&mut self) -> Result<Kind, Error> {
        let not = self.take("!");
        let negate = !not && self.take("-");
        if not || negate {
            let expected = if negate { Kind::F32 } else { Kind::Bool };
            if self.expression(5)? != expected {
                let token = if negate { "-" } else { "!" };
                return Err(format!("{token:?} needs {}", expected.value()).into());
            }
            self.ops.push(if negate { Op::Negate } else { Op::Not });
            return Ok(expected);
        }
        if self.take("(") {
            let kind = self.expression(0)?;
            if !self.take(")") {
                return Err("a \"(\" has no closing \")\"".into());
            }
            return Ok(kind);
        }
        self.text = self.text.trim_start();
        let len = self
            .text
            .bytes()
            .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.'))
            .count();
        let (word, rest) = self.text.split_at(len);
        self.text = rest;
        if word == "abs" && self.take("(") {
            if self.expression(0)? != Kind::F32 || !self.take(")") {
                return Err("abs(...) needs a number and a closing \")\"".into());
            }
            self.ops.push(Op::Abs);
            return Ok(Kind::F32);
        }
        match word {
            "true" | "false" => {
                self.ops
                    .push(Op::Value(if word == "true" { 1.0 } else { 0.0 }));
                Ok(Kind::Bool)
            }
            _ => {
                if let Some((i, _, kind)) = self.params.get_full(word) {
                    self.ops.push(Op::Param(i));
                    Ok(*kind)
                } else if let Ok(value) = word.parse::<f32>()
                    && value.is_finite()
                {
                    self.ops.push(Op::Value(value));
                    Ok(Kind::F32)
                } else if word.is_empty() {
                    let rest = rest.trim();
                    let at = if rest.is_empty() {
                        "at the end".to_owned()
                    } else {
                        format!("at {rest:?}")
                    };
                    Err(format!("expected a parameter, a number, true or false {at}").into())
                } else {
                    Err(format!("{word:?} is not a parameter, a number, true or false").into())
                }
            }
        }
    }
}
