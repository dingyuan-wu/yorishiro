//! 画图：参考图怎么选，交给后台还是当场画。

use super::*;

/// 交到后台之后给模型的回话（免确认的后台任务，如帮手或主动开口顺手发图）
pub(super) const STARTED: &str = "Started in the background. It is NOT done yet and you have not seen it, so do not describe a result; once ready, the result will attach automatically. \
    Answer the user naturally, in your own voice, as the conversation goes: you can mention in passing that you are on it, but that need not be the whole reply. \
    Do not reuse a sentence you already said earlier in this conversation.";

/// 后台画图已发卡片给用户确认之后给模型的回话
pub(super) const STARTED_CONFIRM: &str = "Sent to the user for confirmation; it will be drawn in the background once they confirm. \
    It is NOT drawn yet and you have not seen it, so do not describe a result; once drawn, the picture will appear right under this message. \
    Answer the user naturally, in your own voice, mentioning that the confirmation card is waiting for them. \
    Do not reuse a sentence you already said earlier in this conversation.";

impl<A: Approver> Tools<'_, A> {
    /// 画图要带的参考图：用户给了就只用用户的，没给才用角色自己的；模型最多收 4 张。
    pub(super) fn refs(&self, args: &Value) -> Vec<String> {
        let mut refs = self.sent_refs(args);
        if refs.is_empty() {
            refs = self.own_refs(args);
        }
        refs.truncate(4);
        refs
    }
    pub(super) fn sent_refs(&self, args: &Value) -> Vec<String> {
        if args["use_attached"].as_bool().unwrap_or(false) { self.attached.to_vec() } else { vec![] }
    }
    pub(super) fn own_refs(&self, args: &Value) -> Vec<String> {
        if args["with_me"].as_bool().unwrap_or(false) { crate::role::refs(self.home, self.role) } else { vec![] }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn generate_image(
        &self,
        prompt: &str,
        prompt_zh: &str,
        size: &str,
        resolution: Option<String>,
        refs: Vec<String>,
        confirm: Option<Card>,
        orig_prompt: &str,
    ) -> Output {
        if let Some(spawner) = self.background {
            let waiting = confirm.is_some();
            spawner.spawn(Job::Image {
                prompt: prompt.into(),
                prompt_zh: prompt_zh.into(),
                size: Some(size.into()),
                resolution,
                refs,
                confirm,
                orig_prompt: orig_prompt.into(),
                anchor_message_id: self.anchor,
            });
            return Output::ok(if waiting { STARTED_CONFIRM } else { STARTED }.into());
        }
        let req = ImageRequest { prompt: prompt.into(), size: Some(size.into()), seed: None, refs, resolution };
        match image::generate(self.images, &self.cfg.image, &req, self.role).await {
            Ok(images) => match images.into_iter().next() {
                Some(img) => Output {
                    text: "The image was generated and is already shown to the user in the chat. Do not mention a file path or where it was saved.".into(),
                    ok: true,
                    image: Some(img),
                    declined: false,
                    confirmed: false,
                },
                None => Output::err("the image service returned no image."),
            },
            Err(e) => Output::err(format!("could not generate the image: {e}")),
        }
    }
}
