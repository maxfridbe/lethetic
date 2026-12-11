import { highlightCode } from "../highlight.js";
import { pythonToolCode } from "./helpers.js";
import { jsx as h } from "../../lib/snabbdom/build/index.js";
import type { VNode } from "../../lib/snabbdom/build/index.js";
import type {
  ProjectionLossView,
  RenderBlockView,
  WebAppSnapshot,
} from "../generated/contracts.js";
import { activitySpinner, uiIcon } from "../icons.js";
import { letheticLogo } from "../brand.js";
import { jsonPreformattedThunk } from "../json.js";
import {
  isMarkdownBlockKind,
  markdownContentThunk,
  toolResultContentThunk,
} from "../markdown.js";
import { boundedText } from "../safety.js";
import { renderBackgroundTasks } from "./background-tasks.js";
import { renderDebugger } from "./debugger.js";
import {
  renderApplicationStatus,
  renderTransportStatus,
} from "./status.js";
import {
  CHAT_ROW_ESTIMATE,
  CHAT_WINDOW_SIZE,
  MAX_DRAFT_LENGTH,
  activityLabel,
  activitySpinnerKind,
  blockLabel,
  chatJsonSegmentAllocations,
  commandForId,
  inputValue,
  markdownBlockUsesJsonHighlighting,
  projectionLossMessages,
  sessionLabel,
  toolBlockUsesJsonHighlighting,
  toolResultUsesAutoRendering,
} from "./helpers.js";
import type { ChatViewContext } from "./state.js";

function renderHeader(context: ChatViewContext): VNode {
  const { snapshot, live, transportStatus } = context.state;
  return (
    <header attrs={{ class: "session-header" }}>
      <button
        attrs={{
          type: "button",
          class: "icon-button palette-button",
          "aria-label": "Open command palette",
          title: "Command palette (Ctrl+P)",
        }}
        props={{ disabled: snapshot === null }}
        on={{ click: context.actions.openPalette }}
      >
        {context.state.paletteIcon ?? letheticLogo()}
      </button>
      <div attrs={{ class: "connection-summary" }}>
        {context.state.headerStatusContent ?? <span attrs={{ title: context.state.headerStatus ?? transportStatus.label }}>
          <span attrs={{ class: `connection-plug ${live ? "is-active" : ""}`, "aria-hidden": "true" }}>{uiIcon("connection")}</span>
          {context.state.headerStatus ?? transportStatus.label}
        </span>}
      </div>
      <div attrs={{ class: "session-summary" }}>
        <span attrs={{ class: "eyebrow" }}>Session</span>
        <div attrs={{ class: "session-name-row" }}>
          <strong>
            {snapshot === null ? "Waiting for state" : sessionLabel(snapshot)}
          </strong>
          <button
            attrs={{
              type: "button",
              class: "icon-button session-rename",
              "aria-label": "Name or rename the current session",
              title: "Rename session",
            }}
            props={{ disabled: !live || snapshot === null }}
            on={{
              click: () => {
                if (snapshot === null) {
                  return;
                }
                const command = commandForId(snapshot, "name-session");
                if (command !== null) {
                  context.actions.invokeCommand(command);
                }
              },
            }}
          >
            {uiIcon("edit")}
          </button>
        </div>
      </div>
      {context.state.headerActions ?? null}
    </header>
  );
}

function projectionLosses(block: RenderBlockView): readonly ProjectionLossView[] {
  return block.tool === null
    ? [block.content_loss, block.title_loss]
    : [block.content_loss, block.title_loss, block.tool.payload_loss];
}

function renderProjectionLossNotices(block: RenderBlockView): VNode | null {
  const messages = projectionLossMessages(projectionLosses(block));
  if (messages.length === 0) {
    return null;
  }
  return (
    <div attrs={{ class: "projection-loss-notices", role: "note" }}>
      {messages.map((message) => (
        <p attrs={{ class: "truncation-note" }}>{message}</p>
      ))}
    </div>
  );
}

export function chatBlockAnchor(
  snapshot: WebAppSnapshot,
  index: number,
): string | null {
  const hasSyntheticNotice = snapshot.blocks.truncated;
  if (hasSyntheticNotice && index === 0) {
    return null;
  }
  const ordinal =
    snapshot.blocks.omitted_before + index - (hasSyntheticNotice ? 1 : 0);
  return `block-${ordinal}`;
}

function renderBlock(
  block: RenderBlockView,
  index: number,
  maxJsonSegments: number,
  anchor: string | null,
  actions: VNode | null,
  codeActions?: (code: string, language: string | null) => VNode | null,
  copyContents?: (content: string) => void,
  originalPython = false,
  setPythonOriginal?: (original: boolean) => void,
  speechAction: VNode | null = null,
): VNode {
  if (block.kind === "divider") {
    return (
      <div
        key={anchor ?? `synthetic-block-${index}`}
        attrs={{
          class: "chat-divider",
          role: "separator",
          "data-chat-index": String(index),
          ...(anchor === null ? {} : { "data-chat-anchor": anchor }),
        }}
      >
        <span>{block.title ?? "Conversation boundary"}</span>
        {renderProjectionLossNotices(block)}
      </div>
    );
  }
  const content = block.tool?.payload ?? block.content;
  const displayContent = boundedText(content);
  const python = pythonToolCode(block);
  const parsed = python !== null && !originalPython;
  const pythonDisplay = python === null ? "" : boundedText(python);
  const renderedContent = parsed ? <pre attrs={{ class: "python-tool-code", "data-python-view": "parsed" }}><code attrs={{ class: "code-highlight" }}>{highlightCode(pythonDisplay, block.tool?.tool_name === "dotnet" ? "csharp" : "python") ?? [pythonDisplay]}</code></pre> : isMarkdownBlockKind(block.kind)
    ? markdownContentThunk(
        block.kind,
        displayContent,
        markdownBlockUsesJsonHighlighting(block),
        maxJsonSegments,
        codeActions,
      )
    : toolResultUsesAutoRendering(block)
      ? toolResultContentThunk(
          displayContent,
          block.tool?.payload_loss.truncation !== null,
          maxJsonSegments,
        )
      : jsonPreformattedThunk(
          "block",
          displayContent,
          toolBlockUsesJsonHighlighting(block),
          maxJsonSegments,
        );
  return (
    <article
      key={anchor ?? `synthetic-block-${index}`}
      attrs={{
        class: `chat-block block-${block.kind}${
          block.success === false ? " is-failure" : ""
        }`,
        "aria-label": blockLabel(block),
        "data-chat-index": String(index),
          ...(anchor === null ? {} : { "data-chat-anchor": anchor }),
      }}
    >
      <header attrs={{ class: "block-header" }}>
        <strong>{block.title ?? blockLabel(block)}</strong>
        {block.tool === null ? null : (
          <span attrs={{ class: "block-kind" }}>{block.tool.kind}</span>
        )}
      </header>
      {content.length === 0 ? null : renderedContent}
      {renderProjectionLossNotices(block)}
      {actions}
      {block.duration_label === null ? null : (
        <p attrs={{ class: "block-duration" }}>⏱ {block.duration_label}</p>
      )}
      {block.usage === null ? null : (
        <details attrs={{ class: "block-usage" }}>
          <summary>Usage</summary>
          <span>{`${block.usage.total_tokens} total tokens`}</span>
          {block.estimated_cost === null ? null : (
            <span>{`${block.estimated_cost.display} estimated`}</span>
          )}
        </details>
      )}
      <footer attrs={{ class: "chat-block-actions" }}>
        {speechAction}
        {python === null ? null : <span attrs={{ class: "python-view-controls", role: "group", "aria-label": "Python code display" }}>
          <button attrs={{ type: "button", "data-python-view": "parsed", "aria-pressed": String(parsed), title: "Show code with indentation and syntax highlighting" }}
            props={{ disabled: !setPythonOriginal }} on={{ click: () => setPythonOriginal?.(false) }}>{uiIcon("code")}Parsed</button>
          <button attrs={{ type: "button", "data-python-view": "original", "aria-pressed": String(!parsed), title: "Show the original tool arguments" }}
            props={{ disabled: !setPythonOriginal }} on={{ click: () => setPythonOriginal?.(true) }}>{uiIcon("file")}Original</button>
        </span>}

        <button attrs={{ type: "button", "data-copy-turn": "", title: "Copy this turn’s contents" }}
          props={{ disabled: !copyContents || !content }} on={{ click: () => copyContents?.(parsed ? python : content) }}>
          {uiIcon("copy")}Copy
        </button>
      </footer>
    </article>
  );
}

function renderChat(context: ChatViewContext): VNode {
  const { snapshot, chatStart, chatWindow } = context.state;
  if (snapshot === null) {
    return (
      <main
        attrs={{
          id: "chat-scroll",
          class: "chat-scroll empty-chat",
          "aria-label": "Conversation",
        }}
      >
        <p>Authenticate to load the conversation.</p>
      </main>
    );
  }
  const blocks = snapshot.blocks.blocks;
  const end = chatWindow?.end ?? Math.min(blocks.length, chatStart + CHAT_WINDOW_SIZE);
  const start = chatWindow?.start ?? Math.max(
    0,
    Math.min(chatStart, Math.max(0, blocks.length - 1)),
  );
  const visible = blocks.slice(start, end);
  const jsonSegmentAllocations = chatJsonSegmentAllocations(visible);
  return (
    <main
      attrs={{
        id: "chat-scroll",
        class: "chat-scroll",
        "aria-label": "Conversation",
        tabindex: "0",
      }}
      on={{
        keydown: context.actions.onChatKeyDown,
        pointerdown: context.actions.onChatManualIntent,
        scroll: context.actions.onChatScroll,
        pointerenter: context.actions.onChatPointer,
        pointerleave: context.actions.onChatPointer,
        focusin: context.actions.onChatFocus,
        focusout: context.actions.onChatFocus,
        touchmove: context.actions.onChatManualIntent,
        touchstart: context.actions.onChatManualIntent,
        wheel: context.actions.onChatManualIntent,
      }}
    >
      {snapshot.blocks.omitted_before > 0 ? (
        <div attrs={{ class: "bounded-notice" }}>
          {`${snapshot.blocks.omitted_before} earlier blocks were omitted by the server.`}
        </div>
      ) : null}
      {start > 0 ? (
        <div
          attrs={{ class: "virtual-spacer", "aria-hidden": "true" }}
          style={{ height: `${chatWindow?.top ?? start * CHAT_ROW_ESTIMATE}px` }}
        ></div>
      ) : null}
      <div attrs={{ class: "chat-window" }}>
        {visible.map((block, offset) =>
          renderBlock(
            block,
            start + offset,
            jsonSegmentAllocations[offset] ?? 0,
            chatBlockAnchor(snapshot, start + offset),
            context.state.blockActions?.(block) ?? null,
            context.state.codeActions,
            context.actions.copyContents,
            context.state.originalPythonBlocks?.has(`${snapshot.session.session_id}:${chatBlockAnchor(snapshot, start + offset) ?? start + offset}`) ?? false,
            context.actions.setPythonOriginal ? original => context.actions.setPythonOriginal?.(`${snapshot.session.session_id}:${chatBlockAnchor(snapshot, start + offset) ?? start + offset}`, original) : undefined,
            context.state.speechAction?.(block, `${snapshot.session.session_id}:${chatBlockAnchor(snapshot, start + offset) ?? start + offset}`) ?? null,
          ),
        )}
      </div>
      {end < blocks.length ? (
        <div
          attrs={{ class: "virtual-spacer", "aria-hidden": "true" }}
          style={{ height: `${chatWindow?.bottom ?? (blocks.length - end) * CHAT_ROW_ESTIMATE}px` }}
        ></div>
      ) : null}
      {snapshot.blocks.truncated ? (
        <div attrs={{ class: "bounded-notice warning" }}>
          Conversation content was bounded by the server.
        </div>
      ) : null}
    </main>
  );
}

function renderActivity(context: ChatViewContext): VNode {
  const { snapshot, live } = context.state;
  if (snapshot === null) {
    return <section attrs={{ class: "activity-area is-empty" }}></section>;
  }
  const approval = snapshot.pending_approval;
  const question = snapshot.pending_question;
  const spinnerKind = activitySpinnerKind(snapshot.activity.kind, live);
  return (
    <section
      attrs={{
        class: `activity-area activity-${snapshot.activity.kind}`,
        "aria-label": "Current activity and requests",
      }}
    >
      <div attrs={{ class: "activity-summary" }}>
        <strong>
          {spinnerKind === null ? null : activitySpinner(spinnerKind)}
          <span attrs={{ class: `activity-label${spinnerKind === "regular" ? " is-processing" : ""}` }}>{activityLabel(snapshot.activity.kind)}{context.state.thinkingLine ? <span attrs={{class: "thinking-line", "aria-hidden": "true"}}> · {context.state.thinkingLine}</span> : null}</span>
        </strong>
        {snapshot.activity.progress_percent === null ? null : (
          <progress
            attrs={{ "aria-label": "Activity progress" }}
            props={{ value: snapshot.activity.progress_percent, max: 100 }}
          ></progress>
        )}
      </div>
      {approval === null ? null : (
        <button
          attrs={{ type: "button", class: "attention-card" }}
          props={{ disabled: !live }}
          on={{ click: () => context.actions.openPanel("tool_approval") }}
        >
          <strong>
            {uiIcon("warning")}
            {approval.tool_name}
          </strong>
          <span>{approval.description}</span>
          <span>Review approval</span>
        </button>
      )}
      {question === null ? null : (
        <button
          attrs={{ type: "button", class: "attention-card" }}
          props={{ disabled: !live }}
          on={{ click: () => context.actions.openPanel("ask_user") }}
        >
          <strong>{uiIcon("warning")}Answer requested</strong>
          <span>
            {question.questions[0]?.prompt ?? "The agent has a question."}
          </span>
          <span>
            {question.content_truncated
              ? "Question unavailable remotely — open to cancel"
              : "Open question"}
          </span>
        </button>
      )}
    </section>
  );
}

function renderComposer(context: ChatViewContext): VNode {
  const { snapshot, live, draft, dictation } = context.state;
  const voice = dictation?.available && dictation.enabled ? dictation : null;
  const canSubmit =
    live &&
    snapshot?.activity.fully_idle === true &&
    draft.trim().length > 0 && !voice?.active;
  const rows = Math.max(
    2,
    Math.min(10, draft.split("\n").length + Math.floor(draft.length / 96)),
  );
  return (
    <form
      attrs={{ class: "composer", "aria-label": "Prompt composer" }}
      on={{
        submit: (event: SubmitEvent) => {
          event.preventDefault();
          context.actions.submitPrompt();
        },
        dragover: (event: DragEvent) => {
          if (event.dataTransfer?.types.includes("Files") === true) event.preventDefault();
        },
        drop: (event: DragEvent) => {
          const files = Array.from(event.dataTransfer?.files ?? []);
          if (files.length > 0) {
            event.preventDefault();
            context.actions.addImages(files);
          }
        },
      }}
    >
      {context.state.personaAvatar ?? null}
      {context.state.attachments.length > 0 ? (
        <div attrs={{ class: "composer-attachments", "aria-label": "Attached images" }}>
          {context.state.attachments.map((attachment, index) => (
            <span attrs={{ class: "attachment-chip", title: `${attachment.width}x${attachment.height}` }}>
              <img attrs={{ src: attachment.thumb, alt: `image ${attachment.width}x${attachment.height}`, width: "48", height: "48" }} />
              <button
                attrs={{ type: "button", class: "attachment-remove", "aria-label": "Remove image" }}
                on={{ click: () => context.actions.removeImage(index) }}
              >
                x
              </button>
            </span>
          ))}
        </div>
      ) : null}
      <label attrs={{ for: "composer-input", class: "sr-only" }}>Prompt</label>
      <textarea
        attrs={{
          id: "composer-input",
          maxlength: String(MAX_DRAFT_LENGTH),
          rows: String(rows),
          placeholder: live
            ? context.state.promptPlaceholder ?? "Type a prompt. Enter submits; Shift+Enter adds a line. Ctrl+P opens commands."
            : "Waiting for a synchronized connection…",
        }}
        props={{ value: draft, disabled: !live || snapshot === null }}
        on={{
          input: (event: InputEvent) =>
            context.actions.updateDraft(inputValue(event)),
          paste: (event: ClipboardEvent) => {
            const files = Array.from(event.clipboardData?.files ?? []).filter((file) =>
              file.type.startsWith("image/"),
            );
            if (files.length > 0) {
              event.preventDefault();
              context.actions.addImages(files);
            }
          },
          keydown: (event: KeyboardEvent) => {
            if (
              event.key === "Enter" &&
              !event.shiftKey &&
              !event.isComposing
            ) {
              event.preventDefault();
              context.actions.submitPrompt();
            }
          },
        }}
      ></textarea>
      <div attrs={{ class: "composer-actions" }}>
        <input
          attrs={{ type: "file", id: "composer-attach-input", accept: "image/png,image/jpeg,image/webp,image/gif", multiple: "", hidden: "" }}
          on={{
            change: (event: Event) => {
              const input = event.target as HTMLInputElement;
              context.actions.addImages(Array.from(input.files ?? []));
              input.value = "";
            },
          }}
        />
        <button
          attrs={{ type: "button", class: "attach-button", title: "Attach image (or paste / drop one)" }}
          props={{ disabled: !live }}
          on={{ click: () => document.getElementById("composer-attach-input")?.click() }}
        >
          Attach
        </button>
        {snapshot?.activity.cancellable === true ? (
          <button
            attrs={{ type: "button", class: "danger-button" }}
            props={{ disabled: !live }}
            on={{ click: context.actions.stop }}
          >
            {uiIcon("stop")}
            Stop
          </button>
        ) : null}
        <button
          attrs={{ type: voice ? "button" : "submit", class: `primary-button${voice ? " dictation-send" : ""}${voice?.active ? " dictation-active" : ""}`,
            title: voice ? "Click to send · hold to dictate · release to add text" : "Send prompt",
            ...(voice ? {"aria-pressed": String(voice.active), "data-dictation-send": ""} : {}) }}
          props={{ disabled: voice?.hold.phase === "transcribing" || (!canSubmit && !voice?.usable) }}
          on={voice ? {
            pointerdown: (event: PointerEvent) => voice.down(event),
            pointerup: (event: PointerEvent) => voice.up(event),
            pointercancel: (event: PointerEvent) => voice.pointerCancel(event),
            lostpointercapture: (event: PointerEvent) => voice.pointerCancel(event),
            keydown: (event: KeyboardEvent) => voice.keyDown(event),
            keyup: (event: KeyboardEvent) => voice.keyUp(event),
            contextmenu: (event: Event) => { if (voice.active) event.preventDefault(); },
            click: (event: MouseEvent) => { event.preventDefault(); if (!voice.click()) context.actions.submitPrompt(); },
          } : {}}
        >
          {voice?.hold.phase === "transcribing" ? activitySpinner("regular") : uiIcon(voice?.active ? "microphone" : "send")}
          {voice?.label ?? "Send"}
        </button>
      </div>
      {voice ? <div attrs={{class: "dictation-status", role: "status", "aria-live": "polite"}}>
        <span>{voice.status}</span>
        {voice.hold.phase === "recording" ? <meter attrs={{min: "0", max: "1", value: String(voice.level), "aria-label": "Microphone level"}} /> : null}
        {voice.active ? <button attrs={{type: "button", title: "Cancel dictation"}} on={{click: () => voice.hold.cancel()}}>{uiIcon("close")} Cancel</button> : null}
      </div> : null}
    </form>
  );
}

export function renderChatView(context: ChatViewContext): VNode {
  const { state } = context;
  const debuggerOpen = state.snapshot?.debugger.open === true;
  const debuggerVisible =
    debuggerOpen &&
    (state.debuggerWide || !state.debuggerDrawerDismissed);
  const debuggerMode = state.debuggerWide ? "debugger-wide" : "debugger-narrow";
  return (
    <div
      attrs={{
        id: "app",
        class: `app-shell ${debuggerMode}${debuggerVisible ? " debugger-open" : ""}`,
        "data-connection": state.transportStatus.phase,
        "data-debugger": debuggerVisible ? "open" : "closed",
        "aria-busy": state.live ? "false" : "true",
      }}
    >
      {renderHeader(context)}
      <div
        attrs={{
          class: `workspace ${debuggerMode}${debuggerVisible ? " has-debugger" : ""}`,
        }}
      >
        <div attrs={{ class: `conversation-column${state.filesPane == null ? "" : " has-files"}` }}>
          {state.filesPane}
          {renderChat(context)}
          {renderActivity(context)}
          {renderComposer(context)}
        </div>
        {renderDebugger(context)}
      </div>
      {state.customStatus ?? <div attrs={{ class: "status-stack" }}>
        {renderBackgroundTasks(state.snapshot)}
        {renderApplicationStatus(state.snapshot)}
      </div>}
      {state.customStatus ? null : renderTransportStatus(state)}
      <div
        attrs={{
          class: "sr-only",
          role: "status",
          "aria-live": "polite",
          "aria-atomic": "true",
        }}
      >
        {state.toast ?? state.transportStatus.label}
      </div>
      {state.toast === null ? null : (
        <div attrs={{ class: "toast", role: "status" }}>{state.toast}</div>
      )}
      {state.overlay}
    </div>
  );
}
