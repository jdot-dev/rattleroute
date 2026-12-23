//! Static endpoint choices for operators. No remote registry, key discovery
//! or entitlement assumptions. Keep the vendor reference next to each URL.
use super::config::Api;
use serde::Serialize;

#[derive(Serialize)]
pub(super) struct Provider {
    pub id: &'static str,
    pub api: Api,
    pub base_url: &'static str,
    pub docs: &'static str,
}

const fn chat(id: &'static str, base_url: &'static str, docs: &'static str) -> Provider {
    Provider {
        id,
        api: Api::Openai,
        base_url,
        docs,
    }
}

pub(super) const PRESETS: &[Provider] = &[
    Provider { id: "anthropic", api: Api::Anthropic, base_url: "https://api.anthropic.com/v1", docs: "https://platform.claude.com/docs/en/api/messages/create" },
    chat("cerebras", "https://api.cerebras.ai/v1", "https://inference-docs.cerebras.ai/capabilities/reasoning"),
    chat("cohere", "https://api.cohere.ai/compatibility/v1", "https://docs.cohere.com/docs/compatibility-api"),
    chat("deepinfra", "https://api.deepinfra.com/v1/openai", "https://docs.deepinfra.com/chat/overview"),
    chat("deepseek", "https://api.deepseek.com", "https://api-docs.deepseek.com/"),
    chat("fireworks", "https://api.fireworks.ai/inference/v1", "https://docs.fireworks.ai/tools-sdks/openai-compatibility"),
    chat("gemini", "https://generativelanguage.googleapis.com/v1beta/openai", "https://ai.google.dev/gemini-api/docs/openai"),
    chat("groq", "https://api.groq.com/openai/v1", "https://console.groq.com/docs/openai"),
    chat("huggingface", "https://router.huggingface.co/v1", "https://huggingface.co/docs/inference-providers/index"),
    chat("minimax", "https://api.minimax.io/v1", "https://platform.minimax.io/docs/guides/text-generation"),
    chat("mistral", "https://api.mistral.ai/v1", "https://docs.mistral.ai/api/endpoint/chat"),
    chat("moonshot", "https://api.moonshot.ai/v1", "https://platform.moonshot.ai/docs/guide/start-using-kimi-api"),
    chat("nvidia", "https://integrate.api.nvidia.com/v1", "https://docs.api.nvidia.com/nim/reference/llm-apis"),
    chat("openai", "https://api.openai.com/v1", "https://developers.openai.com/api/reference/resources/chat/subresources/completions/methods/create"),
    chat("opencode", "https://opencode.ai/inference/openai/v1", "https://opencode.ai/docs/console/harnesses/"),
    chat("opencode-go", "https://opencode.ai/inference/go/openai/v1", "https://opencode.ai/docs/console/harnesses/"),
    chat("perplexity", "https://api.perplexity.ai/orchestrator/v1", "https://docs.perplexity.ai/docs/getting-started/overview"),
    chat("sambanova", "https://api.sambanova.ai/v1", "https://docs.sambanova.ai/docs/en/integrations/goose"),
    chat("siliconflow", "https://api.siliconflow.com/v1", "https://docs.siliconflow.com/en/api-reference/chat-completions/chat-completions"),
    chat("together", "https://api.together.ai/v1", "https://docs.together.ai/docs/administration/api-keys"),
    chat("venice", "https://api.venice.ai/api/v1", "https://docs.venice.ai/api-reference/endpoint/chat/completions"),
    chat("xai", "https://api.grok.com/v1", "https://docs.grok.com/developers/model-capabilities/text/comparison"),
    chat("zai", "https://api.z.ai/api/paas/v4", "https://docs.z.ai/guides/overview/quick-start"),
];
