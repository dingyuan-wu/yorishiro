import type { StreamEvent } from "./api";
import { useEffect, useRef, useState } from "react";

/** 排着队、还没发出去的一句话。模型和思考开关按发出时的算 */
export type Queued = {
  regenerate?: number;
  key: number;
  role: string;
  text: string;
  images: string[];
  model?: string;
  think?: boolean;
  chatOnly?: boolean;
  narrator?: boolean;
};

export function useChat(run: (turn: Queued) => Promise<void>) {
  /** 当前正在流式回复的是否为 `@旁白` 通道（角色无感） */
  const [replyNarrator, setReplyNarrator] = useState(false);
  /** 发出了、还没轮到的话，按发出的先后。一次只跑一轮（后端也排队），跑完一轮取下一条 */
  const [queue, setQueue] = useState<Queued[]>([]);
  /** 给读屏的：她刚说完的那一句 */
  const [said, setSaid] = useState("");
  /** 正在进行的这一轮的编号：停止按钮按它停，不会停到别的窗口的那一轮 */
  const turnKey = useRef<string>();
  /** 正在生成的回复；null 表示空闲 */
  const [streaming, setStreaming] = useState<string | null>(null);
  /** 正在回复的是哪个角色。回复绑在发出时的角色上：换去看别的角色时，它的流式内容、卡片都不显示在这边 */
  const [replying, setReplying] = useState<string>();
  /** 正在执行的工具；生成中刚画出来的图 */
  const [activity, setActivity] = useState<string>();
  const [liveImages, setLiveImages] = useState<string[]>([]);
  /** 正在生成的这一轮的思考过程 */
  const [liveThinking, setLiveThinking] = useState("");
  const busy = streaming !== null;
  // 空闲了就取队首的那条去跑。取出和标成忙在同一次渲染里，不会取两次
  useEffect(() => {
    if (busy || !queue.length) return;
    const [next, ...rest] = queue;
    setQueue(rest);
    void run(next);
  }, [busy, queue]);

  function receive(event: StreamEvent) {
    switch (event.type) {
      case "delta":
        setStreaming((s) => (s ?? "") + event.text);
        break;
      case "thinking":
        setLiveThinking((t) => t + event.text);
        break;
      case "image":
        setLiveImages((l) => [...l, event.b64]);
        break;
      case "tool":
        setActivity(event.status === "start" ? event.name : undefined);
        break;
    }
  }

  function startTurn(target: string, key: string, narrator: boolean) {
    setReplying(target);
    setReplyNarrator(narrator);
    turnKey.current = key;
    setStreaming("");
    setLiveThinking("");
  }

  function finishTurn() {
    turnKey.current = undefined;
    setStreaming(null);
    setReplying(undefined);
    setReplyNarrator(false);
    setActivity(undefined);
    setLiveImages([]);
    setLiveThinking("");
  }

  return {
    startTurn,
    finishTurn,
    busy,
    queue,
    setQueue,
    replyNarrator,
    said,
    setSaid,
    streaming,
    replying,
    activity,
    liveImages,
    liveThinking,
    receive,
    turnKey,
  };
}
