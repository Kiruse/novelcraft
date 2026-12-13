use std::borrow::Cow;
use std::num::{ParseFloatError, ParseIntError};

use chumsky::prelude::*;
use kiruklaw_agent_loop::{AgentToolDescriptor, AgentToolset};
use serde::{Deserialize, Serialize};

use crate::error::EngineError;
use crate::game::engine::ModelProvider;
use crate::game::state::GameStateView;
use crate::util::Version;
use crate::util::prompting::{PromptFormatter, PromptifyResult};
use crate::v;

#[derive(Debug, thiserror::Error)]
pub enum QuillScriptError {
  #[error("Integer parse error: {0}")]
  ParseInt(#[from] ParseIntError),

  #[error("Float parse error: {0}")]
  ParseFloat(#[from] ParseFloatError),
}

/// A custom gameplay module defined by a runtime script in
/// a custom interpreted language.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuillModule {
  /// Both the module identifier as well as the name of the `<name>.quill`
  /// script file that will be loaded from the registry.
  pub name: String,
  pub quill_version: Version,
  pub module_version: Version,
  // tools: HashMap<String, QuillTool>,
  // ast: QuillAst,
}

impl super::IGameplayModule for QuillModule {
  async fn init(
    &self,
    ctx: &super::GameplayModuleInitContext<'_>,
    model_provider: &impl ModelProvider,
  ) -> Result<(), EngineError> {
    // TODO
    Ok(())
  }

  async fn context(&self, state: crate::game::state::GameState, f: &mut PromptFormatter) -> PromptifyResult {
    // TODO
    Ok(())
  }
}

impl AgentToolset<GameStateView> for QuillModule {
  #[inline]
  fn name(&self) -> Cow<'_, str> {
    Cow::Borrowed(self.name.as_str())
  }

  #[inline]
  fn tools(&self) -> Vec<AgentToolDescriptor> {
    // TODO
    vec![]
    // self.tools.values().map(|tool| tool.descriptor()).collect()
  }

  fn handle<'a>(
    &'a self,
    ctx: GameStateView,
    tool_name: &str,
    args: String,
  ) -> std::pin::Pin<Box<dyn Future<Output = String> + Send + 'a>>
    where GameStateView: 'a
  {
    todo!()
  }
}

#[derive(Debug, Clone)]
pub enum QuillTop<'src> {
  Fn {
    ident: &'src str,
    args: Vec<QuillFnArg<'src>>,
    ret: QuillFnArg<'src>,
  },
  Event {
    name: &'src str,
    trigger: QuillExpr<'src>,
    then: Vec<QuillStmt<'src>>,
    prompt: &'src str,
  },
  /// A series of statements that write to the prompt writer.
  Ctx(Vec<QuillStmt<'src>>),
  /// A tool is essentially a function that always returns a string.
  Tool {
    ident: &'src str,
    args: Vec<QuillFnArg<'src>>,
    then: Vec<QuillStmt<'src>>,
  },
}

#[derive(Debug, Clone)]
pub struct QuillFnArg<'src> {
  pub name: String,
  pub ty: QuillType,
  pub def: Option<QuillExpr<'src>>,
}

/// JSON-compatible types the Quill language supports.
#[derive(Debug, Clone)]
pub enum QuillType {
  Void,
  Boolean,
  Integer,
  Float,
  String,
  Vec(Box<Self>),
}

#[derive(Debug, Clone)]
pub enum QuillStmt<'src> {
  Var {
    ident: &'src str,
    r#const: bool,
    rhs: Option<QuillExpr<'src>>,
  },
  Expr(QuillExpr<'src>),
}

#[derive(Debug, Clone)]
pub enum QuillExpr<'src> {
  Literal(QuillLiteral<'src>),
  ArithmeticNegate(Box<QuillExpr<'src>>),
  BooleanNegate(Box<QuillExpr<'src>>),
  Paren(Box<QuillExpr<'src>>),
  Index(Box<QuillExpr<'src>>),
  Assign {
    ident: &'src str,
    rhs: Box<QuillExpr<'src>>,
  },
}

#[derive(Debug, Clone)]
pub enum QuillLiteral<'src> {
  Boolean(bool),
  Integer(i64),
  Float(f64),
  String(&'src str),
}

type Err<'src> = extra::Err<Rich<'src, char>>;

pub fn parser<'src>() -> impl Parser<'src, &'src str, QuillModule, Err<'src>> {
  let ident = any()
    .filter(|c: &char| c.is_alphabetic() || *c == '_')
    .repeated()
    .at_least(1)
    .to_slice();

  let module = just("module")
    .padded()
    .ignore_then(ident)
    .then_ignore(just(';'));

  let version = just("version")
    .padded()
    .ignore_then(semver())
    .then(just(',')
      .padded()
      .ignore_then(semver())
      .or_not()
    )
    .then_ignore(just(';'));

  module
    .then(version)
    .map(|(module, version)| QuillModule {
      name: module.to_string(),
      quill_version: version.0,
      module_version: version.1.unwrap_or(v!("0.1")),
    })
    // .then(choice((
    //
    // )))
}

fn semver<'src>() -> impl Parser<'src, &'src str, Version, Err<'src>> {
  let int = text::int(10)
    .try_map(|s: &str, span| s.parse::<i64>().map_err(|e| Rich::custom(span, e.to_string())));

  let part = just('.').ignore_then(int);

  let semver_label = just('-')
    .ignore_then(any()
      .filter(|c: &char| c.is_ascii_alphanumeric() || *c == '.')
      .repeated()
      .at_least(1)
      .collect());

  int
    .then(part.then(part.or_not()).or_not())
    .then(semver_label.or_not())
    .map(|((major, minor_patch), label)| Version {
      major: major as u8,
      minor: match minor_patch {
        Some((minor, _)) => minor as u8,
        None => 0,
      },
      patch: match minor_patch {
        Some((_, Some(patch))) => patch as u16,
        _ => 0,
      },
      label,
    })
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn test_semver() {
    assert_eq!(semver().parse("1.0.0").unwrap(), Version { major: 1, ..Default::default() });
    assert_eq!(semver().parse("0.1.1").unwrap(), Version { minor: 1, patch: 1, ..Default::default() });
    assert_eq!(semver().parse("1").unwrap(), Version { major: 1, ..Default::default() });
    assert_eq!(semver().parse("1.0").unwrap(), Version { major: 1, ..Default::default()} );
  }
}
