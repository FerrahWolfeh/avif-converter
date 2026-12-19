//! Reading a generation's settings out of ComfyUI's `prompt`: the graph the
//! server ran, one entry per node (`{"id": {"class_type", "inputs"}}`), in
//! which an input is either a literal or a link, `["node id", output slot]`.
//!
//! Nothing here runs nodes. Text built by nodes (string concatenation,
//! primitives) is rebuilt for the nodes we know, and left out otherwise.

use std::collections::{HashSet, VecDeque};

use serde_json::{Map, Value};

/// What a generation was made with. Fields the graph doesn't tell are `None`.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Generation {
    /// File name of the checkpoint or diffusion model, as ComfyUI lists it.
    pub checkpoint: Option<String>,
    /// LoRAs in the order they're applied: file name and model strength.
    pub loras: Vec<(String, f64)>,
    pub sampler: Option<String>,
    pub scheduler: Option<String>,
    pub steps: Option<u64>,
    pub cfg: Option<f64>,
    pub seed: Option<u64>,
    pub denoise: Option<f64>,
    /// The text that reaches the text encoders, joined with ", " when the
    /// conditioning combines several.
    pub positive: Option<String>,
    pub negative: Option<String>,
}

/// Inputs under which an image or latent arrives; followed first when
/// looking for the sampler behind an image.
const IMAGE_INPUTS: [&str; 6] = [
    "images",
    "image",
    "samples",
    "pixels",
    "src_image",
    "latent",
];

/// How far to follow links when rebuilding a value.
const MAX_DEPTH: usize = 64;

impl Generation {
    /// Reads the generation behind node `output` (the node that saved the
    /// image, ComfyUI's `unique_id`), or, with `None`, behind the graph's
    /// output nodes.
    #[must_use]
    pub fn from_prompt(prompt: &Value, output: Option<&str>) -> Self {
        let Some(graph) = prompt.as_object() else {
            return Self::default();
        };
        let starts = match output {
            Some(id) => vec![id.to_owned()],
            None => output_nodes(graph),
        };
        let Some(sampler) = find_sampler(graph, starts) else {
            return Self::default();
        };
        read_sampler(graph, &sampler)
    }

    /// Artist tags in the positive prompt: terms starting with `@`, as Anima
    /// writes them, without the `@`, weights or brackets.
    #[must_use]
    pub fn artists(&self) -> Vec<String> {
        let mut artists = Vec::new();
        let Some(text) = &self.positive else {
            return artists;
        };
        for term in text.split([',', '.', '\n', '|']) {
            let term = term.trim().trim_start_matches(['(', '[', '{']);
            let Some(name) = term.strip_prefix('@') else {
                continue;
            };
            let name = name.split(':').next().unwrap_or_default();
            let name = name.trim_end_matches([')', ']', '}']).replace('\\', "");
            let name = name.trim();
            if !name.is_empty() && !artists.iter().any(|a| a == name) {
                artists.push(name.to_owned());
            }
        }
        artists
    }
}

struct Node<'a> {
    class: &'a str,
    inputs: &'a Map<String, Value>,
}

fn node<'a>(graph: &'a Map<String, Value>, id: &str) -> Option<Node<'a>> {
    let node = graph.get(id)?.as_object()?;
    Some(Node {
        class: node.get("class_type")?.as_str()?,
        inputs: node.get("inputs")?.as_object()?,
    })
}

/// The node a link input points at.
fn link(value: &Value) -> Option<String> {
    match value.as_array()?.as_slice() {
        [Value::String(id), slot] if slot.is_number() => Some(id.clone()),
        [Value::Number(id), slot] if slot.is_number() => Some(id.to_string()),
        _ => None,
    }
}

/// Nodes no other node takes input from, saving nodes first.
fn output_nodes(graph: &Map<String, Value>) -> Vec<String> {
    let used: HashSet<String> = graph
        .values()
        .filter_map(|n| n.get("inputs")?.as_object())
        .flat_map(|inputs| inputs.values().filter_map(link))
        .collect();
    let mut outputs: Vec<&String> = graph.keys().filter(|id| !used.contains(*id)).collect();
    outputs.sort_by_key(|id| {
        let saves = node(graph, id).is_some_and(|n| n.class.contains("Save"));
        (!saves, id.len(), id.to_string())
    });
    outputs.into_iter().cloned().collect()
}

fn is_sampler(class: &str) -> bool {
    class.contains("KSampler") || class.starts_with("SamplerCustom")
}

/// The first sampler upstream of `starts`, nearest first.
fn find_sampler(graph: &Map<String, Value>, starts: Vec<String>) -> Option<String> {
    let mut seen = HashSet::new();
    let mut queue: VecDeque<String> = starts.into();
    while let Some(id) = queue.pop_front() {
        if !seen.insert(id.clone()) {
            continue;
        }
        let Some(n) = node(graph, &id) else { continue };
        if is_sampler(n.class) {
            return Some(id);
        }
        // A switch passes on one of its inputs only.
        if let Some(on) = switch_state(&n) {
            let key = if on { "on_true" } else { "on_false" };
            queue.extend(n.inputs.get(key).and_then(link));
            continue;
        }
        let (images, rest): (Vec<_>, Vec<_>) = n
            .inputs
            .iter()
            .partition(|(k, _)| IMAGE_INPUTS.contains(&k.as_str()));
        queue.extend(images.into_iter().chain(rest).filter_map(|(_, v)| link(v)));
    }
    None
}

/// For a switch node with a literal state, which way it's set.
fn switch_state(n: &Node) -> Option<bool> {
    if !n.class.contains("Switch") || !n.inputs.contains_key("on_true") {
        return None;
    }
    n.inputs.get("switch")?.as_bool()
}

/// An input's literal value, looking through links to nodes that only hold
/// one (primitives and the like).
fn literal<'a>(graph: &'a Map<String, Value>, value: &'a Value, depth: usize) -> Option<&'a Value> {
    let Some(id) = link(value) else {
        return Some(value);
    };
    if depth >= MAX_DEPTH {
        return None;
    }
    let n = node(graph, &id)?;
    ["value", "seed", "noise_seed", "int", "float", "number"]
        .into_iter()
        .find_map(|k| n.inputs.get(k))
        .and_then(|v| literal(graph, v, depth + 1))
}

fn input<'a>(graph: &'a Map<String, Value>, n: &Node<'a>, key: &str) -> Option<&'a Value> {
    literal(graph, n.inputs.get(key)?, 0)
}

fn input_str(graph: &Map<String, Value>, n: &Node, key: &str) -> Option<String> {
    Some(input(graph, n, key)?.as_str()?.to_owned())
}

fn input_f64(graph: &Map<String, Value>, n: &Node, key: &str) -> Option<f64> {
    input(graph, n, key)?.as_f64()
}

fn input_u64(graph: &Map<String, Value>, n: &Node, key: &str) -> Option<u64> {
    input(graph, n, key)?.as_u64()
}

/// The node a link input of `n` points at.
fn linked<'a>(graph: &'a Map<String, Value>, n: &Node<'a>, key: &str) -> Option<Node<'a>> {
    node(graph, &link(n.inputs.get(key)?)?)
}

fn read_sampler(graph: &Map<String, Value>, id: &str) -> Generation {
    let Some(s) = node(graph, id) else {
        return Generation::default();
    };
    let mut g = Generation {
        seed: input_u64(graph, &s, "seed").or_else(|| input_u64(graph, &s, "noise_seed")),
        steps: input_u64(graph, &s, "steps"),
        cfg: input_f64(graph, &s, "cfg"),
        denoise: input_f64(graph, &s, "denoise"),
        sampler: input_str(graph, &s, "sampler_name"),
        scheduler: input_str(graph, &s, "scheduler"),
        ..Generation::default()
    };

    // SamplerCustom(Advanced): sampler and sigmas come from their own nodes.
    if let Some(sampler) = linked(graph, &s, "sampler") {
        g.sampler = g
            .sampler
            .or_else(|| input_str(graph, &sampler, "sampler_name"));
    }
    if let Some(sigmas) = linked(graph, &s, "sigmas") {
        g.scheduler = g
            .scheduler
            .or_else(|| input_str(graph, &sigmas, "scheduler"));
        g.steps = g.steps.or_else(|| input_u64(graph, &sigmas, "steps"));
        g.denoise = g.denoise.or_else(|| input_f64(graph, &sigmas, "denoise"));
    }
    if let Some(noise) = linked(graph, &s, "noise") {
        g.seed = g.seed.or_else(|| input_u64(graph, &noise, "noise_seed"));
    }

    // SamplerCustomAdvanced takes model, conditioning and cfg from a guider.
    let guider = linked(graph, &s, "guider");
    let holder = guider.as_ref().unwrap_or(&s);
    if guider.is_some() {
        g.cfg = g.cfg.or_else(|| input_f64(graph, holder, "cfg"));
    }

    if let Some(model) = holder.inputs.get("model").and_then(link) {
        read_model(graph, &model, &mut g);
    }
    let text = |key: &str, positive: bool| {
        let texts = conditioning_text(graph, holder.inputs.get(key)?, positive, 0);
        (!texts.is_empty()).then(|| texts.join(", "))
    };
    g.positive = text("positive", true).or_else(|| text("conditioning", true));
    g.negative = text("negative", false);
    g
}

/// Walks the model input up to its loader, collecting LoRAs on the way.
fn read_model(graph: &Map<String, Value>, start: &str, g: &mut Generation) {
    let mut seen = HashSet::new();
    let mut id = start.to_owned();
    let mut loras = Vec::new();
    while seen.insert(id.clone()) {
        let Some(n) = node(graph, &id) else { break };
        if let Some(name) = ["ckpt_name", "unet_name"]
            .into_iter()
            .find_map(|k| input_str(graph, &n, k))
        {
            g.checkpoint = Some(name);
            break;
        }
        if let Some(name) = input_str(graph, &n, "lora_name") {
            let strength = input_f64(graph, &n, "strength_model")
                .or_else(|| input_f64(graph, &n, "strength"))
                .unwrap_or(1.0);
            if strength != 0.0 {
                loras.push((name, strength));
            }
        }
        match n.inputs.get("model").and_then(link) {
            Some(next) => id = next,
            None => break,
        }
    }
    // Collected from the sampler back; applied from the loader on.
    loras.reverse();
    g.loras = loras;
}

/// The prompts behind a conditioning input.
fn conditioning_text(
    graph: &Map<String, Value>,
    value: &Value,
    positive: bool,
    depth: usize,
) -> Vec<String> {
    let Some(n) = link(value).and_then(|id| node(graph, &id)) else {
        return vec![];
    };
    if depth >= MAX_DEPTH {
        return vec![];
    }
    if n.class.contains("TextEncode") {
        let text = ["text", "text_g", "prompt"]
            .into_iter()
            .find_map(|k| text_value(graph, n.inputs.get(k)?, 0));
        return text
            .map(|t| t.trim().to_owned())
            .into_iter()
            .filter(|t| !t.is_empty())
            .collect();
    }
    // Nodes that take both sides (ControlNet and the like): keep to ours.
    let side = if positive { "positive" } else { "negative" };
    let mut texts = Vec::new();
    for (key, v) in n.inputs {
        if key.starts_with("conditioning") || key == side {
            texts.extend(conditioning_text(graph, v, positive, depth + 1));
        }
    }
    texts
}

/// A string input, rebuilding it when a node we know makes it.
fn text_value(graph: &Map<String, Value>, value: &Value, depth: usize) -> Option<String> {
    if let Some(s) = value.as_str() {
        return Some(s.to_owned());
    }
    let n = node(graph, &link(value)?)?;
    if depth >= MAX_DEPTH {
        return None;
    }
    let get = |key: &str| text_value(graph, n.inputs.get(key)?, depth + 1);
    if n.class == "StringConcatenate" {
        let delimiter = get("delimiter").unwrap_or_default();
        return Some(format!(
            "{}{delimiter}{}",
            get("string_a")?,
            get("string_b")?
        ));
    }
    // Primitives and other nodes that pass one string on.
    ["value", "string", "text"].into_iter().find_map(get)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The shape of a real Anima workflow's `prompt` (subgraphs flattened to
    /// `outer:inner` ids, primitives inlined), with other text.
    fn anima() -> Value {
        serde_json::json!({
            "12": {"class_type": "BasicScheduler", "inputs": {"scheduler": "simple", "steps": 30, "denoise": 1.0, "model": ["297", 0]}},
            "13": {"class_type": "KSamplerSelect", "inputs": {"sampler_name": "euler"}},
            "215": {"class_type": "ImageCompare", "inputs": {"image_a": ["312", 0], "image_b": ["309", 0]}},
            "233:227": {"class_type": "StringConcatenate", "inputs": {"string_a": "best quality", "string_b": "@some artist, @other", "delimiter": "."}},
            "233:229": {"class_type": "StringConcatenate", "inputs": {"string_a": ["233:227", 0], "string_b": "1girl, (char \\(series\\):0.6)", "delimiter": "."}},
            "233:231": {"class_type": "StringConcatenate", "inputs": {"string_a": ["233:229", 0], "string_b": "standing", "delimiter": "."}},
            "238": {"class_type": "PrimitiveStringMultiline", "inputs": {"value": "worst quality"}},
            "29": {"class_type": "VAELoader", "inputs": {"vae_name": "vae.safetensors"}},
            "297": {"class_type": "ModelPreviewOverrideKJ", "inputs": {"max_resolution": 1024, "model": ["246", 0]}},
            "246": {"class_type": "LoraLoaderModelOnly", "inputs": {"lora_name": "Anima/style.safetensors", "strength_model": 0.8, "model": ["243", 0]}},
            "243": {"class_type": "LoraLoaderModelOnly", "inputs": {"lora_name": "first.safetensors", "strength_model": 1.0, "model": ["49", 0]}},
            "305:237": {"class_type": "CLIPTextEncode", "inputs": {"text": ["238", 0], "clip": ["50", 0]}},
            "305:5": {"class_type": "CLIPTextEncode", "inputs": {"text": ["233:231", 0], "clip": ["50", 0]}},
            "307": {"class_type": "SamplerCustom", "inputs": {"add_noise": true, "noise_seed": 1_107_516_336_103_595_u64, "cfg": 4.5,
                "model": ["297", 0], "positive": ["305:5", 0], "negative": ["305:237", 0], "sampler": ["13", 0], "sigmas": ["12", 0], "latent_image": ["306", 0]}},
            "306": {"class_type": "EmptyLatentImage", "inputs": {"width": 832, "height": 1216, "batch_size": 1}},
            "309": {"class_type": "VAEDecode", "inputs": {"samples": ["307", 1], "vae": ["29", 0]}},
            "310": {"class_type": "ImageUpscaleWithModel", "inputs": {"upscale_model": ["308", 0], "image": ["309", 0]}},
            "308": {"class_type": "UpscaleModelLoader", "inputs": {"model_name": "4x.safetensors"}},
            "311": {"class_type": "ComfySwitchNode", "inputs": {"switch": true, "on_false": ["309", 0], "on_true": ["310", 0]}},
            "312": {"class_type": "immich_upload", "inputs": {"format": "AVIF", "images": ["311", 0]}},
            "49": {"class_type": "UNETLoader", "inputs": {"unet_name": "NovaAnime.safetensors", "weight_dtype": "default"}},
            "50": {"class_type": "CLIPLoader", "inputs": {"clip_name": "te.safetensors", "type": "cosmos"}}
        })
    }

    #[test]
    fn reads_an_anima_generation() {
        let expected = Generation {
            checkpoint: Some("NovaAnime.safetensors".into()),
            loras: vec![
                ("first.safetensors".into(), 1.0),
                ("Anima/style.safetensors".into(), 0.8),
            ],
            sampler: Some("euler".into()),
            scheduler: Some("simple".into()),
            steps: Some(30),
            cfg: Some(4.5),
            seed: Some(1_107_516_336_103_595),
            denoise: Some(1.0),
            positive: Some(
                "best quality.@some artist, @other.1girl, (char \\(series\\):0.6).standing".into(),
            ),
            negative: Some("worst quality".into()),
        };
        assert_eq!(Generation::from_prompt(&anima(), Some("312")), expected);
        // Without the saving node's id, from the graph's outputs.
        assert_eq!(Generation::from_prompt(&anima(), None), expected);
        assert_eq!(expected.artists(), ["some artist", "other"]);
    }

    #[test]
    fn reads_a_plain_ksampler() {
        let prompt = serde_json::json!({
            "3": {"class_type": "KSampler", "inputs": {"seed": 5, "steps": 20, "cfg": 7.0, "sampler_name": "dpmpp_2m",
                "scheduler": "karras", "denoise": 1.0, "model": ["4", 0], "positive": ["6", 0], "negative": ["7", 0], "latent_image": ["5", 0]}},
            "4": {"class_type": "CheckpointLoaderSimple", "inputs": {"ckpt_name": "sd15.ckpt"}},
            "6": {"class_type": "CLIPTextEncode", "inputs": {"text": "a cat", "clip": ["4", 1]}},
            "7": {"class_type": "CLIPTextEncode", "inputs": {"text": "", "clip": ["4", 1]}},
            "8": {"class_type": "VAEDecode", "inputs": {"samples": ["3", 0], "vae": ["4", 2]}},
            "9": {"class_type": "SaveImage", "inputs": {"images": ["8", 0]}}
        });
        let g = Generation::from_prompt(&prompt, None);
        assert_eq!(g.checkpoint.as_deref(), Some("sd15.ckpt"));
        assert_eq!(g.positive.as_deref(), Some("a cat"));
        assert_eq!(g.negative, None);
        assert_eq!((g.seed, g.steps, g.cfg), (Some(5), Some(20), Some(7.0)));
    }

    #[test]
    fn unknown_text_nodes_leave_the_prompt_out() {
        let mut prompt = anima();
        prompt["233:227"]["class_type"] = "SomeCustomJoin".into();
        let g = Generation::from_prompt(&prompt, Some("312"));
        assert_eq!(g.positive, None);
        assert_eq!(g.negative.as_deref(), Some("worst quality"));
    }
}
