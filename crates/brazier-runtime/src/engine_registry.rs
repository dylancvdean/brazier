//! Built-in engine identities and the runtime state they activate.
//! Some separately installable engines share a live runtime slot.

use crate::{runtimes, sdcpp, streaming_asr, vllm, voice, whisper, whisperkit};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RuntimeSlot {
    Llama,
    MlxLm,
    MlxVlm,
    Vllm,
    Whisper,
    StreamingAsr,
    SdCpp,
    Voice,
}

struct BuiltinEngine {
    id: &'static str,
    namespaces: &'static [&'static str],
    slot: RuntimeSlot,
}

const BUILTINS: &[BuiltinEngine] = &[
    BuiltinEngine {
        id: runtimes::ENGINE,
        namespaces: &["gguf", "gguf-ext"],
        slot: RuntimeSlot::Llama,
    },
    BuiltinEngine {
        id: "mlx-lm",
        namespaces: &["mlx", "mlx-ext"],
        slot: RuntimeSlot::MlxLm,
    },
    BuiltinEngine {
        id: "mlx-vlm",
        namespaces: &["mlx-vlm", "mlx-vlm-ext"],
        slot: RuntimeSlot::MlxVlm,
    },
    BuiltinEngine {
        id: vllm::ENGINE,
        namespaces: &["vllm"],
        slot: RuntimeSlot::Vllm,
    },
    BuiltinEngine {
        id: whisper::ENGINE,
        namespaces: &["whisper"],
        slot: RuntimeSlot::Whisper,
    },
    BuiltinEngine {
        id: whisperkit::ENGINE,
        namespaces: &["whisperkit"],
        slot: RuntimeSlot::Whisper,
    },
    BuiltinEngine {
        id: streaming_asr::ENGINE,
        namespaces: &["streaming-asr"],
        slot: RuntimeSlot::StreamingAsr,
    },
    BuiltinEngine {
        id: sdcpp::ENGINE,
        namespaces: &["sdcpp-image", "sdcpp-video"],
        slot: RuntimeSlot::SdCpp,
    },
    BuiltinEngine {
        id: voice::ENGINE,
        namespaces: &["personaplex"],
        slot: RuntimeSlot::Voice,
    },
    BuiltinEngine {
        id: voice::ENGINE_MLX,
        namespaces: &[],
        slot: RuntimeSlot::Voice,
    },
    BuiltinEngine {
        id: voice::ENGINE_VLLM_OMNI,
        namespaces: &["vllm-omni"],
        slot: RuntimeSlot::Voice,
    },
    BuiltinEngine {
        id: voice::ENGINE_FISH_MLX,
        namespaces: &["fish-mlx"],
        slot: RuntimeSlot::Voice,
    },
];

pub(crate) fn builtin_for_model(model_id: &str) -> Option<&'static str> {
    let (namespace, _) = model_id.split_once(':')?;
    BUILTINS
        .iter()
        .find(|engine| engine.namespaces.contains(&namespace))
        .map(|engine| engine.id)
}

pub(crate) fn runtime_slot(engine_id: &str) -> Option<RuntimeSlot> {
    BUILTINS
        .iter()
        .find(|engine| engine.id == engine_id)
        .map(|engine| engine.slot)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_slots_preserve_distinct_engine_ids() {
        assert_eq!(
            builtin_for_model("whisperkit:tiny"),
            Some(whisperkit::ENGINE)
        );
        assert_eq!(runtime_slot(whisperkit::ENGINE), Some(RuntimeSlot::Whisper));
        assert_eq!(builtin_for_model("personaplex:voice"), Some(voice::ENGINE));
        assert_eq!(runtime_slot(voice::ENGINE_MLX), Some(RuntimeSlot::Voice));
        assert_eq!(runtime_slot("unknown"), None);
    }

    #[test]
    fn external_library_ids_keep_their_builtin_engine() {
        assert_eq!(
            builtin_for_model("gguf-ext:drive/model"),
            Some(runtimes::ENGINE)
        );
        assert_eq!(builtin_for_model("mlx-ext:drive/model"), Some("mlx-lm"));
        assert_eq!(
            builtin_for_model("mlx-vlm-ext:drive/model"),
            Some("mlx-vlm")
        );
        assert_eq!(builtin_for_model("gguf"), None);
    }

    #[test]
    fn builtin_ids_and_model_namespaces_have_one_owner() {
        let mut ids = std::collections::HashSet::new();
        let mut namespaces = std::collections::HashSet::new();
        for engine in BUILTINS {
            assert!(ids.insert(engine.id), "duplicate engine {}", engine.id);
            for namespace in engine.namespaces {
                assert!(
                    namespaces.insert(namespace),
                    "duplicate namespace {namespace}"
                );
            }
        }
    }
}
