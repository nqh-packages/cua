// SPDX-License-Identifier: MIT

//! LiteRT-LM C API: one engine, prefilled sessions, and next-token scoring.
//!
//! Ported from Skyfall's `SkyfallLiteRT` (github.com/PycKamil/skyfall, MIT).

use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::path::Path;
use std::ptr;
use std::sync::Arc;

use libloading::Library;

type Handle = *mut c_void;
type Status = c_int;

const INPUT_TEXT: c_int = 0;
const SAMPLER_UNSPECIFIED: c_int = 0;
/// The model bundle's context length.
const CONTEXT_TOKENS: c_int = 4096;

macro_rules! api {
    ($($name:ident: fn($($arg:ty),*);)*) => {
        #[allow(non_snake_case)]
        struct Api {
            last_error: unsafe extern "C" fn() -> *const c_char,
            $($name: unsafe extern "C" fn($($arg),*) -> Status,)*
            _library: Library,
        }

        impl Api {
            fn open(path: &Path) -> Result<Self, String> {
                let library = unsafe { Library::new(path) }
                    .map_err(|error| format!("could not load {}: {error}", path.display()))?;
                unsafe {
                    Ok(Self {
                        last_error: *library
                            .get(b"litert_lm_get_last_error_message\0")
                            .map_err(|error| error.to_string())?,
                        $($name: *library
                            .get(concat!("litert_lm_", stringify!($name), "\0").as_bytes())
                            .map_err(|error| error.to_string())?,)*
                        _library: library,
                    })
                }
            }
        }
    };
}

api! {
    input_data_create: fn(c_int, *const c_void, usize, *mut Handle);
    input_data_delete: fn(Handle);
    engine_settings_create: fn(*const c_char, *const c_char, *const c_char, *const c_char, *mut Handle);
    engine_settings_delete: fn(Handle);
    engine_settings_set_max_num_tokens: fn(Handle, c_int);
    engine_settings_set_litert_dispatch_lib_dir: fn(Handle, *const c_char);
    engine_settings_set_cache_dir: fn(Handle, *const c_char);
    engine_create: fn(Handle, *mut Handle);
    engine_delete: fn(Handle);
    engine_create_session: fn(Handle, Handle, *mut Handle);
    sampler_params_create: fn(c_int, *mut Handle);
    sampler_params_delete: fn(Handle);
    sampler_params_set_top_k: fn(Handle, c_int);
    sampler_params_set_temperature: fn(Handle, f32);
    session_config_create: fn(*mut Handle);
    session_config_delete: fn(Handle);
    session_config_set_apply_prompt_template: fn(Handle, bool);
    session_config_set_sampler_params: fn(Handle, Handle);
    session_config_set_max_output_tokens: fn(Handle, c_int);
    session_delete: fn(Handle);
    session_clone: fn(Handle, *mut Handle);
    session_run_prefill: fn(Handle, *mut Handle, usize);
    session_run_text_scoring: fn(Handle, *const *const c_char, usize, bool, *mut Handle);
    responses_delete: fn(Handle);
    responses_get_num_candidates: fn(Handle, *mut usize);
    responses_has_score_at: fn(Handle, usize, *mut bool);
    responses_get_score_at: fn(Handle, usize, *mut f32);
}

impl Api {
    /// Must run on the thread that made the call, right after it.
    fn check(&self, what: &str, status: Status) -> Result<(), String> {
        if status == 0 {
            return Ok(());
        }
        let detail = unsafe {
            let message = (self.last_error)();
            if message.is_null() {
                String::new()
            } else {
                CStr::from_ptr(message).to_string_lossy().into_owned()
            }
        };
        Err(format!("{what} failed with status {status}: {detail}"))
    }
}

/// Deletes a handle with its own delete function when it goes out of scope.
struct Owned<'a> {
    handle: Handle,
    delete: unsafe extern "C" fn(Handle) -> Status,
    _api: &'a Api,
}

impl Drop for Owned<'_> {
    fn drop(&mut self) {
        unsafe { (self.delete)(self.handle) };
    }
}

fn c_string(text: &str) -> Result<CString, String> {
    CString::new(text).map_err(|_| "text contains a NUL byte".to_owned())
}

fn c_path(path: &Path) -> Result<CString, String> {
    c_string(path.to_str().ok_or("path is not UTF-8")?)
}

struct EngineHandle {
    api: Api,
    handle: Handle,
}

impl Drop for EngineHandle {
    fn drop(&mut self) {
        unsafe { (self.api.engine_delete)(self.handle) };
    }
}

pub struct Engine(Arc<EngineHandle>);

impl Engine {
    /// Text decoder on the Neural Engine, as the model bundle is built. The
    /// compiled graph is cached in `cache_dir`; the first load compiles it.
    pub fn load(model: &Path, library_dir: &Path, cache_dir: &Path) -> Result<Self, String> {
        std::fs::create_dir_all(cache_dir).map_err(|error| error.to_string())?;
        let api = Api::open(&library_dir.join("liblitert-lm.dylib"))?;
        let mut engine = ptr::null_mut();
        {
            let (model, cache, dispatch) =
                (c_path(model)?, c_path(cache_dir)?, c_path(library_dir)?);
            let mut handle = ptr::null_mut();
            let status = unsafe {
                (api.engine_settings_create)(
                    model.as_ptr(),
                    c"npu".as_ptr(),
                    c"gpu".as_ptr(),
                    c"cpu".as_ptr(),
                    &mut handle,
                )
            };
            api.check("engine_settings_create", status)?;
            let settings = Owned {
                handle,
                delete: api.engine_settings_delete,
                _api: &api,
            };
            unsafe {
                api.check(
                    "set_litert_dispatch_lib_dir",
                    (api.engine_settings_set_litert_dispatch_lib_dir)(
                        settings.handle,
                        dispatch.as_ptr(),
                    ),
                )?;
                api.check(
                    "set_cache_dir",
                    (api.engine_settings_set_cache_dir)(settings.handle, cache.as_ptr()),
                )?;
                api.check(
                    "set_max_num_tokens",
                    (api.engine_settings_set_max_num_tokens)(settings.handle, CONTEXT_TOKENS),
                )?;
                api.check(
                    "engine_create",
                    (api.engine_create)(settings.handle, &mut engine),
                )?;
            }
        }
        Ok(Self(Arc::new(EngineHandle {
            api,
            handle: engine,
        })))
    }

    /// A session holding `prompt` in its KV cache.
    pub fn session(&self, prompt: &str) -> Result<Session, String> {
        let api = &self.0.api;
        let mut handle = ptr::null_mut();
        unsafe {
            api.check(
                "sampler_params_create",
                (api.sampler_params_create)(SAMPLER_UNSPECIFIED, &mut handle),
            )?;
            let sampler = Owned {
                handle,
                delete: api.sampler_params_delete,
                _api: api,
            };
            api.check(
                "set_top_k",
                (api.sampler_params_set_top_k)(sampler.handle, 1),
            )?;
            api.check(
                "set_temperature",
                (api.sampler_params_set_temperature)(sampler.handle, 0.0),
            )?;
            handle = ptr::null_mut();
            api.check(
                "session_config_create",
                (api.session_config_create)(&mut handle),
            )?;
            let config = Owned {
                handle,
                delete: api.session_config_delete,
                _api: api,
            };
            api.check(
                "set_apply_prompt_template",
                (api.session_config_set_apply_prompt_template)(config.handle, false),
            )?;
            api.check(
                "set_sampler_params",
                (api.session_config_set_sampler_params)(config.handle, sampler.handle),
            )?;
            api.check(
                "set_max_output_tokens",
                (api.session_config_set_max_output_tokens)(config.handle, 1),
            )?;
            handle = ptr::null_mut();
            api.check(
                "engine_create_session",
                (api.engine_create_session)(self.0.handle, config.handle, &mut handle),
            )?;
        }
        let session = Session {
            engine: self.0.clone(),
            handle,
        };
        session.prefill(prompt)?;
        Ok(session)
    }
}

pub struct Session {
    engine: Arc<EngineHandle>,
    handle: Handle,
}

impl Drop for Session {
    fn drop(&mut self) {
        unsafe { (self.engine.api.session_delete)(self.handle) };
    }
}

impl Session {
    fn prefill(&self, text: &str) -> Result<(), String> {
        let api = &self.engine.api;
        let mut handle = ptr::null_mut();
        unsafe {
            api.check(
                "input_data_create",
                (api.input_data_create)(INPUT_TEXT, text.as_ptr().cast(), text.len(), &mut handle),
            )?;
            let input = Owned {
                handle,
                delete: api.input_data_delete,
                _api: api,
            };
            let mut inputs = [input.handle];
            api.check(
                "session_run_prefill",
                (api.session_run_prefill)(self.handle, inputs.as_mut_ptr(), 1),
            )
        }
    }

    /// Append `suffix` to a copy of this session and return the probability
    /// of each target as the next token, normalized over the targets.
    pub fn score(&self, suffix: &str, targets: &[&str]) -> Result<Vec<f64>, String> {
        let api = &self.engine.api;
        let mut handle = ptr::null_mut();
        api.check("session_clone", unsafe {
            (api.session_clone)(self.handle, &mut handle)
        })?;
        let copy = Session {
            engine: self.engine.clone(),
            handle,
        };
        copy.prefill(suffix)?;

        let texts = targets
            .iter()
            .map(|text| c_string(text))
            .collect::<Result<Vec<_>, _>>()?;
        let pointers: Vec<*const c_char> = texts.iter().map(|text| text.as_ptr()).collect();
        let mut handle = ptr::null_mut();
        let mut scores = Vec::with_capacity(targets.len());
        unsafe {
            api.check(
                "session_run_text_scoring",
                (api.session_run_text_scoring)(
                    copy.handle,
                    pointers.as_ptr(),
                    pointers.len(),
                    false,
                    &mut handle,
                ),
            )?;
            let responses = Owned {
                handle,
                delete: api.responses_delete,
                _api: api,
            };
            let mut count = 0;
            api.check(
                "responses_get_num_candidates",
                (api.responses_get_num_candidates)(responses.handle, &mut count),
            )?;
            if count != targets.len() {
                return Err(format!("scored {count} of {} targets", targets.len()));
            }
            for index in 0..count {
                let (mut present, mut score) = (false, 0f32);
                api.check(
                    "responses_has_score_at",
                    (api.responses_has_score_at)(responses.handle, index, &mut present),
                )?;
                if !present {
                    return Err(format!("target {index} has no score"));
                }
                api.check(
                    "responses_get_score_at",
                    (api.responses_get_score_at)(responses.handle, index, &mut score),
                )?;
                scores.push(f64::from(score));
            }
        }
        Ok(softmax(&scores))
    }
}

fn softmax(scores: &[f64]) -> Vec<f64> {
    let peak = scores.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let weights: Vec<f64> = scores.iter().map(|score| (score - peak).exp()).collect();
    let total: f64 = weights.iter().sum();
    weights.into_iter().map(|weight| weight / total).collect()
}

#[cfg(test)]
mod tests {
    use super::softmax;

    #[test]
    fn softmax_survives_large_negative_scores() {
        let p = softmax(&[-1000.0, -1000.0, -2000.0]);
        assert!((p[0] - 0.5).abs() < 1e-9 && p[2] < 1e-9, "{p:?}");
    }
}
