use serde::{Deserialize, Serialize};
use thiserror::Error;
use wsm_proto::ShaderStage;

pub const SPIRV_MAGIC: u32 = 0x0723_0203;
pub const SPIRV_VERSION_1_5: u32 = 0x0001_0500;
/// Custom generator magic for WSM-RS Metal-to-Vulkan compiler.
pub const WSM_GENERATOR_ID: u32 = 0x5753_0001;

// SPIR-V opcodes
const OP_CAPABILITY: u16 = 17;
const OP_MEMORY_MODEL: u16 = 14;
const OP_ENTRY_POINT: u16 = 15;
const OP_EXECUTION_MODE: u16 = 16;
const OP_NAME: u16 = 5;
const OP_DECORATE: u16 = 71;
const OP_TYPE_VOID: u16 = 19;
const OP_TYPE_FUNCTION: u16 = 33;
const OP_TYPE_FLOAT: u16 = 22;
const OP_TYPE_VECTOR: u16 = 23;
const OP_FUNCTION: u16 = 54;
const OP_LABEL: u16 = 248;
const OP_RETURN: u16 = 253;
const OP_FUNCTION_END: u16 = 56;

// SPIR-V constants
const CAPABILITY_SHADER: u32 = 1;
const ADDRESSING_MODEL_LOGICAL: u32 = 0;
const MEMORY_MODEL_GLSL450: u32 = 1;
const EXEC_MODEL_VERTEX: u32 = 0;
const EXEC_MODEL_FRAGMENT: u32 = 4;
const EXEC_MODEL_GLCOMPUTE: u32 = 5;
const EXEC_MODE_ORIGIN_UPPER_LEFT: u32 = 7;
const EXEC_MODE_LOCAL_SIZE: u32 = 17;
const DECORATION_BINDING: u32 = 33;
const DECORATION_DESCRIPTOR_SET: u32 = 34;

#[derive(Debug, Error)]
pub enum MslTranslateError {
    #[error("MSL source is empty")]
    EmptySource,
    #[error("entry point '{0}' not found in MSL source")]
    EntryPointNotFound(String),
    #[error("invalid SPIR-V output: {0}")]
    InvalidSpirv(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum MslBindingKind {
    Buffer,
    Texture,
    Sampler,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MslBinding {
    pub kind: MslBindingKind,
    pub index: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MslShaderReflection {
    pub stage: ShaderStage,
    pub entry_point: String,
    pub bindings: Vec<MslBinding>,
    pub uses_stage_in: bool,
    pub uses_position: bool,
    pub uses_thread_id: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpirvModule {
    pub words: Vec<u32>,
    pub reflection: MslShaderReflection,
}

impl SpirvModule {
    /// Validate SPIR-V binary header and instruction word boundaries.
    pub fn validate(&self) -> Result<(), MslTranslateError> {
        if self.words.len() < 5 {
            return Err(MslTranslateError::InvalidSpirv("header too short".into()));
        }
        if self.words[0] != SPIRV_MAGIC {
            return Err(MslTranslateError::InvalidSpirv("bad SPIR-V magic".into()));
        }
        let mut idx = 5;
        while idx < self.words.len() {
            let word_count = (self.words[idx] >> 16) as usize;
            if word_count == 0 || idx + word_count > self.words.len() {
                return Err(MslTranslateError::InvalidSpirv(format!(
                    "truncated instruction at word {idx}"
                )));
            }
            idx += word_count;
        }
        Ok(())
    }

    pub fn as_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.words.len() * 4);
        for w in &self.words {
            out.extend_from_slice(&w.to_le_bytes());
        }
        out
    }
}

/// Reflect MSL resource bindings (`[[buffer(N)]]`, `[[texture(N)]]`, `[[sampler(N)]]`) and
/// emit a validated SPIR-V 1.5 module skeleton with the matching entry point and bindings.
/// The shader body is not translated: the module is an empty function used for pipeline
/// layout and cache benchmarking.
pub fn translate_msl_to_spirv(
    stage: ShaderStage,
    entry_point: &str,
    msl_source: &str,
) -> Result<SpirvModule, MslTranslateError> {
    if msl_source.trim().is_empty() {
        return Err(MslTranslateError::EmptySource);
    }
    if !msl_source.contains(entry_point) {
        return Err(MslTranslateError::EntryPointNotFound(
            entry_point.to_string(),
        ));
    }

    let mut bindings = Vec::new();
    extract_attribute_indices(msl_source, "buffer(", MslBindingKind::Buffer, &mut bindings);
    extract_attribute_indices(msl_source, "texture(", MslBindingKind::Texture, &mut bindings);
    extract_attribute_indices(msl_source, "sampler(", MslBindingKind::Sampler, &mut bindings);

    let reflection = MslShaderReflection {
        stage,
        entry_point: entry_point.to_string(),
        bindings,
        uses_stage_in: msl_source.contains("[[stage_in]]"),
        uses_position: msl_source.contains("[[position]]"),
        uses_thread_id: msl_source.contains("[[thread_position_in_grid]]"),
    };

    let words = emit_spirv_words(&reflection);
    let module = SpirvModule { words, reflection };
    module.validate()?;
    Ok(module)
}

fn extract_attribute_indices(
    src: &str,
    pattern: &str,
    kind: MslBindingKind,
    out: &mut Vec<MslBinding>,
) {
    let mut rest = src;
    while let Some(pos) = rest.find(pattern) {
        let after = &rest[pos + pattern.len()..];
        if let Some(end) = after.find(')') {
            if let Ok(index) = after[..end].trim().parse::<u32>() {
                let binding = MslBinding {
                    kind: kind.clone(),
                    index,
                };
                if !out.contains(&binding) {
                    out.push(binding);
                }
            }
            rest = &after[end + 1..];
        } else {
            break;
        }
    }
}

fn emit_spirv_words(refl: &MslShaderReflection) -> Vec<u32> {
    let mut words = Vec::with_capacity(128);

    // ID assignments
    let id_void = 1u32;
    let id_fn_type = 2u32;
    let id_entry = 3u32;
    let id_label = 4u32;
    let id_f32 = 5u32;
    let id_vec4 = 6u32;
    let mut next_id = 7u32;

    let mut binding_ids = Vec::with_capacity(refl.bindings.len());
    for b in &refl.bindings {
        binding_ids.push((next_id, b));
        next_id += 1;
    }

    // 5-word SPIR-V header
    words.push(SPIRV_MAGIC);
    words.push(SPIRV_VERSION_1_5);
    words.push(WSM_GENERATOR_ID);
    words.push(next_id); // Bound
    words.push(0); // Schema

    // OpCapability Shader
    emit_inst(&mut words, OP_CAPABILITY, &[CAPABILITY_SHADER]);

    // OpMemoryModel Logical GLSL450
    emit_inst(
        &mut words,
        OP_MEMORY_MODEL,
        &[ADDRESSING_MODEL_LOGICAL, MEMORY_MODEL_GLSL450],
    );

    // OpEntryPoint
    let exec_model = match refl.stage {
        ShaderStage::Vertex => EXEC_MODEL_VERTEX,
        ShaderStage::Fragment => EXEC_MODEL_FRAGMENT,
        ShaderStage::Compute => EXEC_MODEL_GLCOMPUTE,
    };
    let mut entry_operands = vec![exec_model, id_entry];
    entry_operands.extend(encode_spirv_string(&refl.entry_point));
    emit_inst(&mut words, OP_ENTRY_POINT, &entry_operands);

    // OpExecutionMode
    match refl.stage {
        ShaderStage::Fragment => {
            emit_inst(
                &mut words,
                OP_EXECUTION_MODE,
                &[id_entry, EXEC_MODE_ORIGIN_UPPER_LEFT],
            );
        }
        ShaderStage::Compute => {
            emit_inst(
                &mut words,
                OP_EXECUTION_MODE,
                &[id_entry, EXEC_MODE_LOCAL_SIZE, 8, 8, 1],
            );
        }
        ShaderStage::Vertex => {}
    }

    // Debug names
    let mut name_ops = vec![id_entry];
    name_ops.extend(encode_spirv_string(&refl.entry_point));
    emit_inst(&mut words, OP_NAME, &name_ops);

    // Descriptor set & binding decorations mapped from Metal [[buffer/texture/sampler(N)]]
    for (id, binding) in &binding_ids {
        let vk_binding = match binding.kind {
            MslBindingKind::Buffer => binding.index,
            MslBindingKind::Texture => 16 + binding.index,
            MslBindingKind::Sampler => 32 + binding.index,
        };
        emit_inst(&mut words, OP_DECORATE, &[*id, DECORATION_DESCRIPTOR_SET, 0]);
        emit_inst(&mut words, OP_DECORATE, &[*id, DECORATION_BINDING, vk_binding]);
    }

    // Core types
    emit_inst(&mut words, OP_TYPE_VOID, &[id_void]);
    emit_inst(&mut words, OP_TYPE_FUNCTION, &[id_fn_type, id_void]);
    emit_inst(&mut words, OP_TYPE_FLOAT, &[id_f32, 32]);
    emit_inst(&mut words, OP_TYPE_VECTOR, &[id_vec4, id_f32, 4]);

    // Entry function body
    emit_inst(&mut words, OP_FUNCTION, &[id_void, id_entry, 0, id_fn_type]);
    emit_inst(&mut words, OP_LABEL, &[id_label]);
    emit_inst(&mut words, OP_RETURN, &[]);
    emit_inst(&mut words, OP_FUNCTION_END, &[]);

    words
}

fn emit_inst(out: &mut Vec<u32>, opcode: u16, operands: &[u32]) {
    let word_count = (1 + operands.len()) as u32;
    out.push((word_count << 16) | (opcode as u32));
    out.extend_from_slice(operands);
}

fn encode_spirv_string(s: &str) -> Vec<u32> {
    let mut bytes = s.as_bytes().to_vec();
    bytes.push(0); // NUL terminator
    while !bytes.len().is_multiple_of(4) {
        bytes.push(0);
    }
    bytes
        .as_chunks::<4>().0.iter()
        .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn translates_metal_fragment_shader_to_valid_spirv() {
        let msl = r#"
            #include <metal_stdlib>
            using namespace metal;
            fragment float4 frag_main(
                float4 pos [[position]],
                constant float4& tint [[buffer(0)]],
                texture2d<float> tex [[texture(0)]],
                sampler samp [[sampler(0)]]
            ) {
                return tex.sample(samp, pos.xy) * tint;
            }
        "#;

        let spv = translate_msl_to_spirv(ShaderStage::Fragment, "frag_main", msl).unwrap();
        assert_eq!(spv.words[0], SPIRV_MAGIC);
        assert!(spv.reflection.uses_position);
        assert_eq!(spv.reflection.bindings.len(), 3);
        spv.validate().unwrap();
    }
}
