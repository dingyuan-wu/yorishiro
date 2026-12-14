//! 画图：参考图怎么选，交给后台还是当场画。

use super::*;

// 历史记录靠固定前缀区分等待确认和已启动。
pub(super) fn started(job_id: String, waiting: bool) -> Output {
    let (text, example) = if waiting {
        (format!("Sent to the user for confirmation. {}", prompt!("responses", "Awaiting confirmation")), prompt!("examples", "Awaiting confirmation"))
    } else {
        (format!("Started in the background. {}", prompt!("responses", "Running")), prompt!("examples", "Running"))
    };
    Output { job_id: Some(job_id), example: Some(example), ..Output::ok(text) }
}

impl<A: Approver> Tools<'_, A> {
    pub(super) fn sent_refs(&self, args: &Value) -> Vec<String> {
        if args["use_attached"].as_bool().unwrap_or(false) {
            self.attached.to_vec()
        } else {
            vec![]
        }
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
    ) -> Output {
        if let Some(spawner) = self.background {
            let waiting = confirm.is_some();
            let job_id = uuid::Uuid::new_v4().to_string();
            spawner.spawn(Job::Image {
                prompt: prompt.into(),
                prompt_zh: prompt_zh.into(),
                size: Some(size.into()),
                resolution,
                refs,
                confirm: confirm.map(Box::new),
                job_id: job_id.clone(),
                destination: self.cfg.image.destination(),
                anchor_message_id: self.anchor,
            });
            return started(job_id, waiting);
        }
        let req = ImageRequest { prompt: prompt.into(), size: Some(size.into()), seed: None, refs, resolution };
        match image::generate(self.images, &self.cfg.image, &req, self.role).await {
            Ok(images) => match images.into_iter().next() {
                Some(img) => Output {
                    text: prompt!("responses", "Image delivered").into(),
                    ok: true,
                    image: Some(img),
                    example: Some(prompt!("examples", "Image delivered")),
                    ..Default::default()
                },
                None => Output::err("the image service returned no image."),
            },
            Err(e) => Output::err(format!("could not generate the image: {e}")),
        }
    }
}
