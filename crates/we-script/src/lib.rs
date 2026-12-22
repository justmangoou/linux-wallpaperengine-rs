//! Wallpaper Engine scene scripts: ES modules exporting `update(value)` (and friends), run on
//! QuickJS. Only the parts scene scripts commonly touch are provided: `createScriptProperties()`,
//! `engine`, `input`, `shared`, `console`.

mod scene;
pub use scene::{AnimCommand, Change, CursorEvent, CursorKind, LayerInit, MediaEvent, SceneScripts, SoundCommand};

use rquickjs::{Context, Ctx, Function, Module, Runtime};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("js: {0}")]
    Js(String),
}

pub type Result<T> = std::result::Result<T, Error>;

const PRELUDE: &str = include_str!("scene.js");

pub struct Script {
    _rt: Runtime,
    ctx: Context,
}

pub(crate) fn js_err(ctx: &Ctx<'_>, e: rquickjs::Error) -> Error {
    if let rquickjs::Error::Exception = e {
        let ex = ctx.catch();
        let text = ex
            .as_exception()
            .map(|x| format!("{} {}", x.message().unwrap_or_default(), x.stack().unwrap_or_default()))
            .unwrap_or_else(|| format!("{ex:?}"));
        return Error::Js(text);
    }
    Error::Js(e.to_string())
}

impl Script {
    /// `overrides_json` maps script-property names to values (JSON object text).
    pub fn load(source: &str, overrides_json: &str) -> Result<Self> {
        let rt = Runtime::new().map_err(|e| Error::Js(e.to_string()))?;
        let ctx = Context::full(&rt).map_err(|e| Error::Js(e.to_string()))?;
        ctx.with(|ctx| -> Result<()> {
            ctx.eval::<(), _>(format!("globalThis.__overrides = {overrides_json};")).map_err(|e| js_err(&ctx, e))?;
            ctx.eval::<(), _>(PRELUDE).map_err(|e| js_err(&ctx, e))?;
            let m = Module::declare(ctx.clone(), "script", source).map_err(|e| js_err(&ctx, e))?;
            let (m, p) = m.eval().map_err(|e| js_err(&ctx, e))?;
            p.finish::<()>().map_err(|e| js_err(&ctx, e))?;
            ctx.globals().set("__module", m.namespace().map_err(|e| js_err(&ctx, e))?).map_err(|e| js_err(&ctx, e))?;
            Ok(())
        })?;
        Ok(Self { _rt: rt, ctx })
    }

    /// Whether the module exports a function `name`.
    pub fn has(&self, name: &str) -> bool {
        self.ctx.with(|ctx| ctx.eval::<bool, _>(format!("typeof __module[{name:?}] === 'function'")).unwrap_or(false))
    }

    /// Call `update(value)` for a text property and return the resulting string.
    pub fn update_text(&self, value: &str, runtime_secs: f64) -> Result<String> {
        self.ctx.with(|ctx| {
            ctx.eval::<(), _>(format!("engine.runtime = {runtime_secs};")).map_err(|e| js_err(&ctx, e))?;
            let f: Function = ctx.eval("__module.update").map_err(|e| js_err(&ctx, e))?;
            let out: rquickjs::Value = f.call((value,)).map_err(|e| js_err(&ctx, e))?;
            if out.is_undefined() || out.is_null() {
                return Ok(value.to_string());
            }
            let s: rquickjs::String =
                ctx.globals().get::<_, Function>("String").and_then(|s| s.call((out,))).map_err(|e| js_err(&ctx, e))?;
            s.to_string().map_err(|e| js_err(&ctx, e))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SRC: &str = r#"'use strict';
export let __workshopId = '1';
export var scriptProperties = createScriptProperties()
  .addCheckbox({ name: 'upper', label: 'x', value: true })
  .addText({ name: 'prefix', label: 'p', value: 'Day: ' })
  .finish();
export function update(value) {
  let t = new Date(2024, 0, 3);
  const names = ['S','M','T','W','T','F','S'];
  let s = scriptProperties.prefix + names[t.getDay()];
  return scriptProperties.upper ? s.toUpperCase() : s;
}
"#;

    #[test]
    fn text_update_uses_defaults() {
        let s = Script::load(SRC, "{}").unwrap();
        assert!(s.has("update"));
        assert_eq!(s.update_text("old", 0.0).unwrap(), "DAY: W");
    }

    #[test]
    fn overrides_win() {
        let s = Script::load(SRC, r#"{"upper": false, "prefix": "d="}"#).unwrap();
        assert_eq!(s.update_text("old", 0.0).unwrap(), "d=W");
    }

    #[test]
    fn syntax_errors_are_reported() {
        assert!(Script::load("export function (", "{}").is_err());
    }

    #[test]
    fn undefined_return_keeps_value() {
        let s = Script::load("export function update(v) {}", "{}").unwrap();
        assert_eq!(s.update_text("keep", 0.0).unwrap(), "keep");
    }
}
