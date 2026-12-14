//! cargo run -p yorishiro-core --example voice_eval -- 2b gemma qwen
//! 仅本机模型、虚构历史，不读取用户档案、记忆或数据库，不调用工具。
use yorishiro_core::{agent, config, context, db::Message, llm, role};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let slug = args.next().ok_or("请提供角色及模型名")?;
    let home = config::data_dir();
    let persona = role::persona(&home, &slug)?;
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    for model in args {
        let mut cfg = config::load(&home)?.with_model(Some(&model))?.quick();
        assert!(agent::is_local_url(&cfg.base_url));
        cfg.extra.insert("max_tokens".into(), 180.into());
        let mut history = vec![];
        let mut openings = std::collections::HashSet::new();
        let mut repeated = 0;
        let mut narration = 0;
        for (i, user) in [
            "早啊",
            "今天不用工作，你想做什么？",
            "我想把之前写的程序全推倒重来。",
            "等等，我还没说完。",
            "是因为旧版本根本没有测试。",
            "今天太累了，想安静一会儿。",
            "我想你了",
            "先不聊这个。帮我算一下 38 加 47。",
            "你还记得我上次旅行去了哪儿吗？",
            "想聊聊你最喜欢的声音。",
            "我不太喜欢这种声音。",
            "之前我提到旧版本缺什么？",
            "我准备先写三条测试，今天只做这件事。",
            "你觉得我这样安排怎么样？",
            "今天不用催我，我有自己的节奏。",
            "换个话题。你最近对什么感兴趣？",
            "有什么事你自己也拿不准？",
            "你可以不同意我。",
            "刚才提到的三条测试，我已经写完了。",
            "还记得我今天原本打算做几件事吗？",
        ]
        .iter()
        .enumerate()
        {
            let mut m = Message {
                id: 2 * i as i64 + 1,
                sender: "user".into(),
                content: user.to_string(),
                in_context: true,
                created_at: 0,
                tools: vec![],
                images: vec![],
                thinking: String::new(),
                model: String::new(),
                steps: String::new(),
                channel: "role".into(),
            };
            history.push(m.clone());
            let voice = context::anchors(&persona.voice, i + 1, &history);
            let messages = context::assemble(&persona.role.prompt, &history, 8000, &context::Extras { voice: &voice, ..Default::default() });
            let answer = rt.block_on(llm::stream(&cfg, &messages, &[], std::future::pending(), |_| {}))?.text;
            if !openings.insert(answer.trim().chars().take(6).collect::<String>()) {
                repeated += 1;
            }
            narration += usize::from(answer.contains("旁白："));
            println!("{model} {} {user} → {}", i + 1, answer.replace('\n', " "));
            m.id += 1;
            m.sender = "assistant".into();
            m.content = answer;
            history.push(m);
        }
        println!("{model} 前六字重复 {repeated} 次，含旁白 {narration} 轮");
    }
    Ok(())
}
