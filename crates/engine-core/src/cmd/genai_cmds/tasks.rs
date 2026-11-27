//! Generative Fill's tasks: a few jobs people do over and over (remove an object, remove text,
//! replace a background, add something, change a colour or material, extend the scene, fill the
//! empty bands along the edges), each with a prompt written
//! out in full for the model. A short description typed for a task ("a wooden table") is set into
//! its prompt, so what is sent says the same careful things every time: keep the lighting, the
//! perspective and the texture, add no text, leave the rest alone. Image models follow a detailed
//! English instruction far better than a few words.
//!
//! The list is data: `layer.generative.tasks` reports it, the prompt dialog draws a button per
//! task from it, and `edit.generativeFill`'s `task` param picks one.

use serde::Serialize;
use serde_json::{Value, json};

/// Where a task's prompt takes what the person typed.
const SLOT: &str = "{prompt}";

/// One task.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FillTask {
    /// Its stable id, the `task` param's value.
    pub id: &'static str,
    /// Its button's label.
    pub label: &'static str,
    /// What to type for it, shown in the empty prompt field.
    pub hint: &'static str,
    /// Must something be typed?
    pub needs_prompt: bool,
    /// The instruction sent, with [`SLOT`] where the typed text goes.
    pub prompt: &'static str,
    /// The instruction sent when nothing is typed (for a task that doesn't need it).
    pub bare: &'static str,
}

/// The tasks, in the order their buttons show.
pub const TASKS: &[FillTask] = &[
    FillTask {
        id: "remove",
        label: "Remove",
        hint: "Optional: what is behind it (a brick wall, sand)",
        needs_prompt: false,
        prompt: "Remove everything in the masked area and rebuild what was behind it: {prompt}. Continue the surrounding surfaces, texture, pattern, lighting, shadows and perspective through the area seamlessly. Add no new objects, people, text or logos.",
        bare: "Remove everything in the masked area and rebuild what was behind it from the surrounding picture. Continue the surrounding surfaces, texture, pattern, lighting, shadows and perspective through the area seamlessly. Add no new objects, people, text or logos.",
    },
    FillTask {
        id: "removeText",
        label: "Remove Text",
        hint: "Optional: the surface under it (red leather, wood)",
        needs_prompt: false,
        prompt: "Remove all text, letters, numbers, logos, watermarks and printed graphics in the masked area, leaving the bare surface underneath: {prompt}. Rebuild that surface exactly as it continues around the mask, with the same material, colour, grain, texture, curvature, lighting and perspective. Leave no faint, ghosted or partial letters. Add no new text.",
        bare: "Remove all text, letters, numbers, logos, watermarks and printed graphics in the masked area, leaving the bare surface underneath. Rebuild that surface exactly as it continues around the mask, with the same material, colour, grain, texture, curvature, lighting and perspective. Leave no faint, ghosted or partial letters. Add no new text.",
    },
    FillTask {
        id: "background",
        label: "Replace Background",
        hint: "The new background (a sunny beach, a white studio)",
        needs_prompt: true,
        prompt: "Replace the background in the masked area with {prompt}. Match the lighting direction, colour temperature, perspective, camera height and depth of field of the subject outside the mask, so both look photographed together, with natural contact shadows. Keep the subject's edges clean. Add no text or logos.",
        bare: "",
    },
    FillTask {
        id: "add",
        label: "Add Object",
        hint: "What to add (a cup of coffee, a small dog)",
        needs_prompt: true,
        prompt: "Add {prompt} in the masked area, sized and placed naturally for the scene. Match the scene's perspective, lighting direction, shadows, reflections, colour grading, sharpness and image grain, so it looks photographed in place. Change nothing outside the mask. Add no text or logos.",
        bare: "",
    },
    FillTask {
        id: "recolor",
        label: "Change Color",
        hint: "The new colour or material (navy blue velvet, brushed gold)",
        needs_prompt: true,
        prompt: "Change the object in the masked area to {prompt}. Keep its exact shape, outline, folds, seams, edges and details, and keep its highlights, shadows and reflections consistent with the scene's lighting. Change nothing else.",
        bare: "",
    },
    FillTask {
        id: "extend",
        label: "Extend Scene",
        hint: "Optional: what the scene continues with",
        needs_prompt: false,
        prompt: "Continue the picture through the masked area as the scene naturally extends: {prompt}. Match the horizon, perspective, lighting, colours, textures and level of detail of the picture around it, with no seams. Add no text, logos or frames.",
        bare: "Continue the picture through the masked area as the scene naturally extends. Match the horizon, perspective, lighting, colours, textures and level of detail of the picture around it, with no seams. Add no text, logos or frames.",
    },
    FillTask {
        id: FILL_EDGES,
        label: "Fill Empty Edges",
        hint: "Optional: what the surroundings are (a wooden table, a warm room)",
        needs_prompt: false,
        prompt: "The masked areas are empty bands along the edges of the picture. Extend the photo outward through them as the same scene continues beyond its frame, with {prompt}. Carry on everything that reaches each edge (the background, surfaces, objects partly in frame, light and blur) with the same perspective, camera angle, depth of field, lighting, colours, noise and grain. The bands start exactly where the photo stops: the new content must run straight on from the photo's last row or column, so that no line, step, edge or change in brightness, colour, sharpness or blur shows where they meet, as if the camera had taken a wider picture. What the bands show now is a dark, blurred placeholder, not part of the scene: replace all of it and keep none of its darkness. Fill every masked pixel: leave nothing white, blank or flat. Keep the unmasked photo exactly as it is. Do not repeat or mirror the main subject, and add no new subjects, text, logos, frames or borders.",
        bare: "The masked areas are empty bands along the edges of the picture. Extend the photo outward through them as the same scene continues beyond its frame. Carry on everything that reaches each edge (the background, surfaces, objects partly in frame, light and blur) with the same perspective, camera angle, depth of field, lighting, colours, noise and grain. The bands start exactly where the photo stops: the new content must run straight on from the photo's last row or column, so that no line, step, edge or change in brightness, colour, sharpness or blur shows where they meet, as if the camera had taken a wider picture. What the bands show now is a dark, blurred placeholder, not part of the scene: replace all of it and keep none of its darkness. Fill every masked pixel: leave nothing white, blank or flat. Keep the unmasked photo exactly as it is. Do not repeat or mirror the main subject, and add no new subjects, text, logos, frames or borders.",
    },
];

/// The task Generative Fill Empty Edges runs: the photo carried out through the blank bands
/// along the picture's edges.
pub const FILL_EDGES: &str = "fillEdges";

/// The task with id `id`.
pub fn find(id: &str) -> Option<&'static FillTask> {
    TASKS.iter().find(|t| t.id == id)
}

impl FillTask {
    /// Whether the model is sent the real picture under the selection (an edit in place: Add
    /// Object, Change Color) rather than a placeholder for it (removing, replacing or extending):
    /// a colour or material change has to see the object it changes, and an added object sits on
    /// what is there, while a removal must not see what it removes, or it paints it back.
    pub fn edits_in_place(&self) -> bool {
        matches!(self.id, "add" | "recolor")
    }

    /// The instruction sent for `typed`, or why it can't be. `typed` is trimmed and kept whole;
    /// a trailing full stop is dropped so the sentence it is set into still reads.
    pub fn compose(&self, typed: &str) -> std::result::Result<String, String> {
        let typed = typed.trim().trim_end_matches(['.', '!', ';', ',']).trim();
        if typed.is_empty() {
            if self.needs_prompt {
                return Err(format!("{} needs a description of what to put there", self.label));
            }
            return Ok(self.bare.to_owned());
        }
        Ok(self.prompt.replacen(SLOT, typed, 1))
    }
}

/// `layer.generative.tasks`: the tasks, for a dialog or an agent to offer.
pub fn list() -> Value {
    json!({ "tasks": TASKS })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_task_takes_the_typed_text_once_and_says_what_to_keep() {
        let mut ids = std::collections::HashSet::new();
        for t in TASKS {
            assert!(ids.insert(t.id), "{} twice", t.id);
            assert_eq!(t.prompt.matches(SLOT).count(), 1, "{}", t.id);
            assert!(!t.bare.contains(SLOT), "{}", t.id);
            assert_eq!(t.needs_prompt, t.bare.is_empty(), "{}: a bare prompt exactly when none is needed", t.id);
            let sent = t.compose("a wooden table.").unwrap();
            assert!(sent.contains("a wooden table") && !sent.contains("table.."), "{sent}");
            assert!(sent.contains("lighting"), "{}: keeps the lighting", t.id);
        }
    }

    #[test]
    fn a_task_that_needs_words_refuses_none_and_one_that_doesnt_has_its_own() {
        assert!(find("background").unwrap().compose("  ").is_err());
        let text = find("removeText").unwrap();
        assert_eq!(text.compose("").unwrap(), text.bare);
        assert!(text.compose("").unwrap().contains("ghosted"));
        assert!(find("nope").is_none());
    }

    #[test]
    fn the_list_names_each_task_with_its_button_and_hint() {
        let v = list();
        let tasks = v["tasks"].as_array().unwrap();
        assert_eq!(tasks.len(), TASKS.len());
        assert_eq!(tasks[0]["id"], "remove");
        assert!(tasks.iter().all(|t| t["label"].is_string() && t["hint"].is_string() && t["needsPrompt"].is_boolean()));
    }
}
