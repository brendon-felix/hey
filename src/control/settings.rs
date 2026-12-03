/* -------------------------------------------------------------------------- */
/*                             control/settings.rs                            */
/* -------------------------------------------------------------------------- */

//! `settings`: the user's `/model`, `/think` and `/theme`, and the same for
//! subagents. What the answer in progress was started with stays; the
//! terminal uses the new model and thinking from the next message.

use std::sync::Arc;

use rig_core::completion::ToolAnnotations;
use rig_core::tool::{Tool, ToolContext, ToolExecutionError, args_schema};
use schemars::JsonSchema;
use serde::Deserialize;

use super::{Context, SETTINGS, failed, invalid};
use crate::config::Thinking;
use crate::notes::Crew;
use crate::protocol::ClientAction;

/// What leaves a setting to its default.
const DEFAULT: &str = "default";

const GUIDANCE: &str = "Views or changes the settings the user's `/model`, `/think` and \
`/theme` do, and the model and thinking your subagents use. Call it with nothing to see the \
current ones; call `catalog` (`models`, `thinking`, `themes`) first to see the values each \
accepts.\n\
- `model`: the model you answer with, as `vendor/model`. It applies from the user's next message, \
not to this answer.\n\
- `thinking`: how much you reason, `default` for the model's own. Also from the next message.\n\
- `theme`: the highlighting theme of the user's terminal; it changes at once.\n\
- `subagent_model`: the model subagents you start use from now on, `default` to use yours \
again. This is kept for the conversation.\n\
- `subagent_thinking`: their thinking level, `default` to use yours.\n\
`save` also writes `model`, `thinking` and `theme` to the user's config, so later conversations \
start with them; leave it out unless they asked for that. Switch models only when the user \
asks; a cheaper model for subagents is fine when they ask for one.";

pub struct Settings {
    pub ctx: Arc<Context>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Args {
    /// The model to answer with, as `vendor/model`.
    #[serde(default)]
    pub model: Option<String>,
    /// `default`, `off`, `minimal`, `low`, `medium`, `high`, `xhigh` or `max`.
    #[serde(default)]
    pub thinking: Option<String>,
    /// A highlighting theme's name, as `catalog` lists them.
    #[serde(default)]
    pub theme: Option<String>,
    /// The model subagents use, as `vendor/model`, or `default`.
    #[serde(default)]
    pub subagent_model: Option<String>,
    /// The thinking level subagents use, as `thinking` takes it.
    #[serde(default)]
    pub subagent_thinking: Option<String>,
    /// Also save `model`, `thinking` and `theme` in the user's config.
    #[serde(default)]
    pub save: bool,
}

/// The thinking level `level` names; `None` inside is the model's default.
pub fn level(level: &str) -> Result<Option<Thinking>, ToolExecutionError> {
    match level.trim() {
        DEFAULT => Ok(None),
        named => named.parse::<Thinking>().map(Some).map_err(invalid),
    }
}

impl Settings {
    fn current(&self) -> Result<String, ToolExecutionError> {
        let host = self.ctx.host()?;
        let crew = self.ctx.notes.crew();
        Ok(format!(
            "model: {}\nthinking: {}\ntheme: {}\nsubagent_model: {}\nsubagent_thinking: {}",
            self.ctx.options.model,
            self.ctx.options.thinking.map_or(DEFAULT, Thinking::as_str),
            self.ctx
                .client
                .as_ref()
                .and_then(|client| client.theme.clone())
                .unwrap_or_else(|| "unknown".into()),
            host.subagent_model_for(&self.ctx.notes)
                .unwrap_or_else(|| "the same as model".into()),
            crew.thinking
                .map_or("the same as thinking", Thinking::as_str),
        ))
    }
}

impl Tool for Settings {
    const NAME: &'static str = SETTINGS;
    type Args = Args;
    type Output = String;
    type Error = ToolExecutionError;

    fn description(&self) -> String {
        GUIDANCE.into()
    }

    fn parameters(&self) -> serde_json::Value {
        args_schema::<Args>()
    }

    fn annotations(&self) -> ToolAnnotations {
        ToolAnnotations::default().with_open_world(false)
    }

    async fn call(
        &self,
        _context: &mut ToolContext,
        args: Args,
    ) -> Result<String, ToolExecutionError> {
        let nothing = args.model.is_none()
            && args.thinking.is_none()
            && args.theme.is_none()
            && args.subagent_model.is_none()
            && args.subagent_thinking.is_none();
        if nothing {
            return self.current();
        }
        let host = self.ctx.host()?;
        // Checked all before any is made, so a mistake changes nothing.
        let model = args
            .model
            .as_deref()
            .map(|model| host.model(model.trim()).map(|info| info.reference))
            .transpose()
            .map_err(|error| invalid(format!("{error:#}; `catalog` lists the models")))?;
        let thinking = args.thinking.as_deref().map(level).transpose()?;
        let theme = match args.theme.as_deref().map(str::trim) {
            Some(theme) if crate::render::themes().iter().any(|known| known == theme) => {
                Some(theme.to_owned())
            }
            Some(theme) => {
                return Err(invalid(format!(
                    "no theme `{theme}`; `catalog` (`themes`) lists them"
                )));
            }
            None => None,
        };
        let subagent_model = match args.subagent_model.as_deref().map(str::trim) {
            Some(DEFAULT) => Some(None),
            Some(model) => Some(Some(host.model(model).map(|info| info.reference).map_err(
                |error| invalid(format!("{error:#}; `catalog` lists the models")),
            )?)),
            None => None,
        };
        let subagent_thinking = args.subagent_thinking.as_deref().map(level).transpose()?;

        let mut told = Vec::new();
        let mut shown = false;
        if let Some(model) = model {
            shown |= self
                .ctx
                .terminal(ClientAction::SetModel {
                    model: model.clone(),
                    save: args.save,
                })
                .is_ok();
            told.push(format!("model {model} from the next message"));
        }
        if let Some(thinking) = thinking {
            shown |= self
                .ctx
                .terminal(ClientAction::SetThinking {
                    thinking,
                    save: args.save,
                })
                .is_ok();
            told.push(format!(
                "thinking {} from the next message",
                thinking.map_or(DEFAULT, Thinking::as_str)
            ));
        }
        if let Some(theme) = theme {
            shown |= self
                .ctx
                .terminal(ClientAction::SetTheme {
                    theme: theme.clone(),
                    save: args.save,
                })
                .is_ok();
            told.push(format!("theme {theme}"));
        }
        if !told.is_empty() && !shown {
            return Err(failed(
                "model, thinking and theme belong to hey's interactive terminal, which is not \
                 showing this conversation, so they could not be changed",
            ));
        }
        if subagent_model.is_some() || subagent_thinking.is_some() {
            let mut crew = self.ctx.notes.crew();
            let Crew { model, thinking } = &mut crew;
            if let Some(chosen) = subagent_model {
                *model = chosen;
                told.push(format!(
                    "subagent model {}",
                    model.as_deref().unwrap_or("the same as yours")
                ));
            }
            if let Some(chosen) = subagent_thinking {
                *thinking = chosen;
                told.push(format!(
                    "subagent thinking {}",
                    thinking.map_or("the same as yours", Thinking::as_str)
                ));
            }
            self.ctx.notes.set_crew(crew);
        }
        let saved = match args.save {
            true => "; saved to the user's config",
            false => "; for this session only",
        };
        Ok(format!("Set {}{saved}.", told.join(", ")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levels_are_the_known_ones_or_default() {
        assert_eq!(level("default").unwrap(), None);
        assert_eq!(level(" High ").unwrap(), Some(Thinking::High));
        let error = level("loud").unwrap_err();
        assert!(
            error.message().contains("use one of"),
            "{}",
            error.message()
        );
        for (name, _) in super::super::catalog::thinking_levels() {
            assert!(level(name).is_ok(), "{name}");
        }
    }
}
