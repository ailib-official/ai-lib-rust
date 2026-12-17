//! Protocol manifest structure and implementation
//!
//! This module contains the main ProtocolManifest structure that represents
//! a provider's protocol configuration.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;

use super::config::*;
use super::error::ProtocolError;
use super::metadata_model::{model_entry_from_extra, CapabilityKnown, MetadataModelEntry};
use super::request::UnifiedRequest;
use super::request_defaults::{
    apply_request_defaults, request_defaults_from_extra, RequestDefaultsOptions,
};

/// Protocol manifest structure (parsed from YAML)
///
/// Required fields per schema: id, protocol_version, endpoint, availability, capabilities
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProtocolManifest {
    #[serde(rename = "$schema", skip_serializing_if = "Option::is_none")]
    pub schema: Option<String>,

    // Required fields
    pub id: String,
    /// Alternate lookup keys that resolve to this manifest's `id` (PT-ARCH-005).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aliases: Option<Vec<String>>,
    pub protocol_version: String,
    pub endpoint: EndpointDefinition,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub availability: Option<AvailabilityConfig>,
    pub capabilities: Capabilities,

    // Provider metadata (required in manifests)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub status: String,   // stable/beta/deprecated
    pub category: String, // ai_provider / model_provider / third_party_aggregator
    pub official_url: String,
    pub support_contact: String,

    // Auth and configuration
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<AuthConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub payload_format: Option<String>,
    #[serde(default)]
    pub parameter_mappings: HashMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub response_format: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub response_paths: Option<HashMap<String, String>>,

    // Streaming and features
    #[serde(skip_serializing_if = "Option::is_none")]
    pub streaming: Option<StreamingConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub features: Option<FeaturesConfig>,

    // Endpoints and services
    #[serde(skip_serializing_if = "Option::is_none")]
    pub endpoints: Option<HashMap<String, EndpointConfig>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub services: Option<HashMap<String, ServiceConfig>>,

    // API families
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_families: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_api_family: Option<String>,

    // Tooling and termination
    #[serde(skip_serializing_if = "Option::is_none")]
    pub termination: Option<TerminationConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tooling: Option<ToolingConfig>,

    // Error handling and resilience
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_policy: Option<RetryPolicy>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_classification: Option<ErrorClassification>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rate_limit_headers: Option<RateLimitHeaders>,

    // Experimental features
    #[serde(skip_serializing_if = "Option::is_none")]
    pub experimental_features: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capability_profile: Option<serde_json::Value>,

    /// Catch-all for forward compatibility — unknown manifest keys land here.
    #[serde(default, flatten)]
    pub extra: HashMap<String, serde_json::Value>,
}

impl ProtocolManifest {
    /// Unified `tool_calling` block: V2 nests under `capabilities`; root-level keys may land in `extra`.
    pub fn tool_calling(&self) -> Option<&serde_json::Value> {
        self.capabilities
            .tool_calling
            .as_ref()
            .or_else(|| self.extra.get("tool_calling"))
    }

    /// Check if protocol supports a specific capability
    pub fn supports_capability(&self, capability: &str) -> bool {
        match capability {
            "streaming" => self.capabilities.streaming,
            "tools" => self.capabilities.tools,
            "vision" => self.capabilities.vision,
            "agentic" => self.capabilities.agentic,
            "parallel_tools" => self.capabilities.parallel_tools,
            "reasoning" => self.capabilities.reasoning,
            "multimodal" => {
                self.capabilities.multimodal || self.capabilities.vision || self.capabilities.audio
            }
            "audio" => self.capabilities.audio,
            "structured_output" => self.capabilities.structured_output,
            "mcp_client" => self.capabilities.mcp_client,
            _ => false,
        }
    }

    /// Experimental (ME-001): lookup `metadata.models.<model_id>` when present.
    pub fn metadata_model_entry(&self, model_id: &str) -> Option<MetadataModelEntry> {
        model_entry_from_extra(&self.extra, model_id)
    }

    /// Whether this model accepts a non-text input modality, preferring model facts over ads.
    ///
    /// - Known model fact wins (Yes/No)
    /// - Unknown / missing model entry → provider-level ads (`vision` / `audio` / `multimodal`)
    pub fn supports_input_modality_for_model(&self, model_id: &str, modality: &str) -> bool {
        let known = self
            .metadata_model_entry(model_id)
            .map(|e| e.supports_input_modality(modality))
            .unwrap_or(CapabilityKnown::Unknown);

        let provider = match modality {
            "image" => self.supports_capability("vision") || self.supports_capability("multimodal"),
            "audio" => self.supports_capability("audio") || self.supports_capability("multimodal"),
            "video" => self.supports_capability("multimodal"),
            "pdf" => {
                // Documents are not advertised via vision/audio ads today; only model facts.
                false
            }
            _ => false,
        };
        known.or_provider(provider)
    }

    /// Experimental (PT-GEN-001 / ALR-GEN-001): generative capability for a model id.
    ///
    /// Prefer `metadata.models.<id>.model_capabilities.<key>` when known.
    /// When unknown/omitted, fail closed (`false`) — provider optional ads for
    /// `image_generation` / `stt` / `tts` are not yet projected onto
    /// [`Capabilities`](crate::protocol::config::Capabilities) booleans.
    ///
    /// `key`: `image_generation` | `speech_to_text` | `text_to_speech`.
    pub fn supports_generative_for_model(&self, model_id: &str, key: &str) -> bool {
        let known = self
            .metadata_model_entry(model_id)
            .map(|e| e.supports_generative_capability(key))
            .unwrap_or(CapabilityKnown::Unknown);
        known.or_provider(false)
    }

    /// Get base URL from endpoint definition
    pub fn get_base_url(&self) -> &str {
        &self.endpoint.base_url
    }

    /// Compile unified request to provider-specific format
    pub fn compile_request(
        &self,
        request: &UnifiedRequest,
    ) -> Result<serde_json::Value, ProtocolError> {
        use crate::utils::PathMapper;

        let mut provider_request = serde_json::json!({});
        let openai_chat = self.response_format.as_deref() == Some("openai_style")
            || self
                .streaming
                .as_ref()
                .and_then(|streaming| streaming.decoder.as_ref())
                .and_then(|decoder| decoder.strategy.as_deref())
                == Some("openai_chat");
        // V2 declares the wire dialect and native tool capability without the
        // legacy v1 field mappings. Honor explicit mappings before dialect defaults.
        let implicit_native_tool_mapping = openai_chat
            && self.protocol_version.starts_with("2.")
            && self
                .tool_calling()
                .and_then(|policy| policy.pointer("/native/supported"))
                .and_then(serde_json::Value::as_bool)
                == Some(true);
        let tool_parameter = |name| {
            self.parameter_mappings
                .get(name)
                .map(String::as_str)
                .or_else(|| implicit_native_tool_mapping.then_some(name))
        };

        // Model is required for most OpenAI-compatible APIs
        let model_path = self
            .parameter_mappings
            .get("model")
            .map(|s| s.as_str())
            .unwrap_or("model");
        PathMapper::set_path(
            &mut provider_request,
            model_path,
            serde_json::Value::String(request.model.clone()),
        )
        .map_err(|e| ProtocolError::ValidationError(format!("Failed to set model: {}", e)))?;

        // Map standard parameters to provider-specific names using PathMapper
        if let Some(temp) = request.temperature {
            if let Some(mapped) = self.parameter_mappings.get("temperature") {
                PathMapper::set_path(
                    &mut provider_request,
                    mapped,
                    serde_json::Value::Number(serde_json::Number::from_f64(temp).ok_or_else(
                        || ProtocolError::ValidationError("Invalid temperature".to_string()),
                    )?),
                )
                .map_err(|e| {
                    ProtocolError::ValidationError(format!("Failed to set temperature: {}", e))
                })?;
            }
        }

        if let Some(max) = request.max_tokens {
            if let Some(mapped) = self.parameter_mappings.get("max_tokens") {
                PathMapper::set_path(
                    &mut provider_request,
                    mapped,
                    serde_json::Value::Number(max.into()),
                )
                .map_err(|e| {
                    ProtocolError::ValidationError(format!("Failed to set max_tokens: {}", e))
                })?;
            }
        }

        if let Some(mapped) = self.parameter_mappings.get("stream") {
            PathMapper::set_path(
                &mut provider_request,
                mapped,
                serde_json::Value::Bool(request.stream),
            )
            .map_err(|e| ProtocolError::ValidationError(format!("Failed to set stream: {}", e)))?;
        }

        // Map messages (format depends on payload_format)
        let messages_path = self
            .parameter_mappings
            .get("messages")
            .map(|s| s.as_str())
            .unwrap_or("messages");
        let mut messages: Vec<serde_json::Value> = Vec::with_capacity(request.messages.len());
        for m in &request.messages {
            let wire = if openai_chat {
                crate::drivers::openai_chat_message(m)
            } else {
                serde_json::to_value(m)
            };
            messages.push(wire.map_err(|e| {
                ProtocolError::ValidationError(format!("Failed to serialize message: {}", e))
            })?);
        }
        PathMapper::set_path(
            &mut provider_request,
            messages_path,
            serde_json::Value::Array(messages),
        )
        .map_err(|e| ProtocolError::ValidationError(format!("Failed to set messages: {}", e)))?;

        // Map tools if present
        if let Some(tools) = &request.tools {
            if let Some(mapped) = tool_parameter("tools") {
                let mut tools_value: Vec<serde_json::Value> = Vec::with_capacity(tools.len());
                for t in tools {
                    tools_value.push(serde_json::to_value(t).map_err(|e| {
                        ProtocolError::ValidationError(format!(
                            "Failed to serialize tool definition: {}",
                            e
                        ))
                    })?);
                }
                PathMapper::set_path(
                    &mut provider_request,
                    mapped,
                    serde_json::Value::Array(tools_value),
                )
                .map_err(|e| {
                    ProtocolError::ValidationError(format!("Failed to set tools: {}", e))
                })?;
            }
        }

        // Map tool_choice if present
        if let Some(tool_choice) = &request.tool_choice {
            if let Some(mapped) = tool_parameter("tool_choice") {
                PathMapper::set_path(&mut provider_request, mapped, tool_choice.clone()).map_err(
                    |e| ProtocolError::ValidationError(format!("Failed to set tool_choice: {}", e)),
                )?;
            }
        }

        if let Some(fmt) = &request.response_format {
            let patch = fmt.to_openai_format();
            if let serde_json::Value::Object(extra) = patch {
                for (k, v) in extra {
                    provider_request[k] = v;
                }
            }
        }

        // Experimental (ALR-REQ-DEFAULTS-RUNTIME-001 / GOV-007): single apply entry
        // after body assemble, before transport.
        let owned_rd = request.request_defaults.as_ref();
        let from_meta = request_defaults_from_extra(&self.extra, &request.model);
        let rd = owned_rd.or(from_meta);
        apply_request_defaults(
            &mut provider_request,
            &RequestDefaultsOptions::new(request.thinking_enabled.unwrap_or(true), rd)
                .with_model_id(request.model.as_str()),
        );

        Ok(provider_request)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{
        message::Message,
        tool::{FunctionDefinition, ToolDefinition},
    };
    use serde_json::json;

    fn chat_manifest(decoder_strategy: &str, native: bool) -> ProtocolManifest {
        serde_json::from_value(json!({
            "id": "test-provider",
            "protocol_version": "2.0",
            "endpoint": {"base_url": "https://example.com"},
            "status": "stable",
            "category": "ai_provider",
            "official_url": "https://example.com",
            "support_contact": "https://example.com",
            "capabilities": {
                "required": ["text", "streaming", "tools"],
                "tool_calling": {"native": {"supported": native}}
            },
            "streaming": {"decoder": {"format": "sse", "strategy": decoder_strategy}}
        }))
        .unwrap()
    }

    fn tool_exchange() -> UnifiedRequest {
        UnifiedRequest {
            model: "test-model".into(),
            operation: "chat".into(),
            tools: Some(vec![ToolDefinition {
                tool_type: "function".into(),
                function: FunctionDefinition {
                    name: "lookup".into(),
                    description: None,
                    parameters: Some(json!({"type": "object"})),
                },
            }]),
            tool_choice: Some(json!("auto")),
            messages: vec![
                Message::assistant_with_tool_calls(
                    None,
                    vec![json!({
                        "id": "call_1", "type": "function",
                        "function": {"name": "lookup", "arguments": "{}"}
                    })],
                ),
                Message::tool("call_1", "fixture result"),
            ],
            ..Default::default()
        }
    }

    #[test]
    fn openai_chat_manifest_compiles_native_definitions_and_paired_history() {
        let body = chat_manifest("openai_chat", true)
            .compile_request(&tool_exchange())
            .unwrap();
        assert_eq!(body["tools"][0]["function"]["name"], "lookup");
        assert_eq!(body["tool_choice"], "auto");
        assert_eq!(body["messages"][0]["tool_calls"][0]["id"], "call_1");
        assert!(body["messages"][0].get("assistant_tool_calls").is_none());
        assert!(body["messages"][0]["content"].is_null());
        assert_eq!(body["messages"][1]["tool_call_id"], "call_1");
    }

    #[test]
    fn tool_defaults_require_openai_wire_and_native_capability() {
        for manifest in [
            chat_manifest("openai_chat", false),
            chat_manifest("anthropic_event_stream", true),
        ] {
            let body = manifest.compile_request(&tool_exchange()).unwrap();
            assert!(body.get("tools").is_none());
            assert!(body.get("tool_choice").is_none());
        }
    }

    #[test]
    fn explicit_tool_mapping_wins_over_wire_default() {
        let mut manifest = chat_manifest("openai_chat", true);
        manifest
            .parameter_mappings
            .insert("tools".into(), "custom.tools".into());
        let body = manifest.compile_request(&tool_exchange()).unwrap();
        assert_eq!(body["custom"]["tools"][0]["function"]["name"], "lookup");
        assert!(body.get("tools").is_none());
    }
}
