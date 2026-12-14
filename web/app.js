"use strict";
const $ = (id) => document.getElementById(id);
const token = new URLSearchParams(location.hash.slice(1)).get("token");
history.replaceState(null, "", location.pathname);
let revision = 0,
  offset = 0,
  issueOffset = 0,
  mapOffset = 0,
  messageOffset = 0,
  current = null,
  total = 0,
  messageTotal = 0,
  issueTotal = 0,
  mapTotal = 0,
  chatDestination = false,
  topicPageCount = 50,
  messagePageCount = 50,
  issuePageCount = 50,
  mapPageCount = 50;
const selected = new Set();
function node(tag, text, parent) {
  const n = document.createElement(tag);
  if (text !== undefined) n.textContent = text;
  if (parent) parent.append(n);
  return n;
}
function input(parent, label, value = "") {
  const l = node("label", label, parent);
  const i = node("input", undefined, l);
  i.value = value;
  return i;
}
function button(parent, label, run) {
  const b = node("button", label, parent);
  b.onclick = () => safe(run);
  return b;
}
async function api(path, body, extra = {}) {
  const response = await fetch(path, {
    method: body === undefined ? "GET" : "POST",
    headers: {
      Authorization: `Bearer ${token}`,
      "Content-Type": "application/json",
      ...extra,
    },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  if (!response.ok) throw new Error(await response.text());
  return response.json();
}
async function safe(run) {
  try {
    $("notice").textContent = "";
    await run();
  } catch (e) {
    $("notice").textContent = e.message;
  }
}
async function act(action) {
  await api("/api/action", { revision, action });
  selected.clear();
  current = null;
  $("messages").replaceChildren();
  $("title").textContent = "Select a conversation";
  await load();
}
async function load() {
  const state = await api(`/api/state?offset=${offset}`);
  revision = state.revision;
  topicPageCount = state.topics.length;
  chatDestination = state.destination === "chat";
  $("group-heading").textContent = chatDestination
    ? "Channels and threads"
    : "Conversations";
  for (const id of ["merge", "move", "split", "rename", "confirm"]) {
    $(id).disabled = chatDestination;
    $(id).hidden = chatDestination;
  }
  for (const id of ["destination", "rename-title"]) {
    $(id).closest("label").hidden = chatDestination;
  }
  total = state.total;
  $("status").textContent =
    `Destination: ${state.destination || "topics"} · Revision ${revision} · ${total} groups · ${state.issue_count} unresolved · ${state.excluded} excluded · ${state.approval ? `Approved for ${state.approval.target_id}` : "Not approved"}\nSHA256 ${state.hash}`;
  $("topics").replaceChildren();
  for (const t of state.topics) {
    const b = button($("topics"), `${t.title} (${t.count})`, async () => {
      current = t;
      messageOffset = 0;
      await messages();
    });
    b.className = "topic";
    node("small", t.id, b);
    if (current?.id === t.id) {
      current = t;
      b.classList.add("selected");
    }
  }
  $("pages").textContent =
    `${chatDestination ? "Channels/threads" : "Topics"} ${Math.min(offset + 1, total)}-${Math.min(offset + topicPageCount, total)} of ${total}`;
  await issues();
  await mappings();
  if (current) await messages();
}
async function messages() {
  if (!current) return;
  const data = await api(
    `/api/messages?topic=${encodeURIComponent(current.id)}&offset=${messageOffset}`,
  );
  if (data.revision !== revision)
    throw new Error("Plan changed. Reload before editing.");
  messageTotal = data.total;
  messagePageCount = data.items.length;
  $("title").textContent = current.title;
  $("rename-title").value = current.title;
  $("audience").textContent =
    `Source audience: ${data.channel.audience} · ${JSON.stringify(data.channel.permission_evidence)}`;
  $("messages").replaceChildren();
  for (const item of data.items) {
    const m = item.message;
    const a = node("article", undefined, $("messages"));
    const l = node("label", undefined, a);
    const c = node("input", undefined, l);
    c.type = "checkbox";
    c.checked = selected.has(m.id);
    c.onchange = () => {
      c.checked ? selected.add(m.id) : selected.delete(m.id);
      selection();
    };
    l.append(
      document.createTextNode(
        `${item.author?.name || m.author_id} · ${m.created_at}`,
      ),
    );
    node("small", `${m.id} · ${item.reason || ""}`, a);
    node(
      "pre",
      m.content.state === "available"
        ? m.content.value
        : `Content unavailable: ${m.content.value}`,
      a,
    );
    detailPage(
      a,
      m.id,
      "chunks",
      item.chunks || [],
      item.chunk_count ?? (item.chunks || []).length,
    );
    if (m.reply_to) node("small", `Reply to ${m.reply_to}`, a);
    detailPage(
      a,
      m.id,
      "attachments",
      item.attachments,
      item.attachment_count ?? item.attachments.length,
    );
  }
  selection();
}
function detailPage(parent, messageId, kind, initial, total) {
  if (!total) return;
  const container = node("div", undefined, parent);
  let offset = 0;
  function render(items) {
    container.replaceChildren();
    for (const [index, item] of items.entries()) {
      node(
        "pre",
        kind === "chunks"
          ? `Reviewed part ${offset + index + 1}/${total} (${[...item].length} characters)\n${item}`
          : `Attachment: ${item.filename}\n${JSON.stringify(item.status)}`,
        container,
      );
    }
    if (offset > 0)
      button(container, `Previous ${kind}`, () =>
        fetchPage(Math.max(0, offset - 50)),
      );
    if (offset + items.length < total)
      button(
        container,
        `Next ${kind} (${offset + items.length}/${total})`,
        () => fetchPage(offset + items.length),
      );
  }
  async function fetchPage(next) {
    const data = await api(
      `/api/details?message=${encodeURIComponent(messageId)}&kind=${kind}&offset=${next}`,
    );
    if (data.revision !== revision)
      throw new Error("Plan changed. Reload before editing.");
    offset = next;
    render(data.items);
  }
  render(initial);
}
function selection() {
  $("selection").textContent =
    `${selected.size} selected across message pages. Messages ${Math.min(messageOffset + 1, messageTotal)}-${Math.min(messageOffset + messagePageCount, messageTotal)} of ${messageTotal}`;
}
async function issues() {
  const s = await api(`/api/state?offset=${issueOffset}`);
  issueTotal = s.issue_count;
  issuePageCount = s.issues.length;
  $("issues").replaceChildren();
  for (const issue of s.issues) {
    const row = node("article", undefined, $("issues"));
    node("pre", issue, row);
    if (/^(media|scope|source-access|reply|content|message):/.test(issue)) {
      const reason = input(row, "Reason for accepting this loss");
      button(row, "Acknowledge", () =>
        act({ type: "acknowledge", issue, reason: reason.value }),
      );
    }
  }
  if (!issueTotal) node("p", "No unresolved issues.", $("issues"));
}
async function mappings() {
  const data = await api(`/api/mappings?offset=${mapOffset}`);
  mapTotal = data.total;
  mapPageCount = Math.min(
    ...[data.channels.length, data.authors.length].filter((n) => n > 0),
  );
  $("mappings").replaceChildren();
  for (const { source: s, mapping: m } of data.channels) {
    const row = node("article", undefined, $("mappings"));
    node("h3", `Channel ${s.name} (${s.id})`, row);
    node(
      "pre",
      `Audience: ${s.audience}\nEvidence: ${JSON.stringify(s.permission_evidence)}`,
      row,
    );
    if (chatDestination && s.kind === "thread") {
      node(
        "p",
        `Must share category and audience with parent channel ${s.parent_id}.`,
        row,
      );
    }
    const key = input(
        row,
        "Target category key",
        m?.target_key ||
          (chatDestination && s.kind === "thread" ? s.parent_id : s.id),
      ),
      name = input(row, "Category name", m?.name || s.name),
      groups = input(
        row,
        "Target group IDs, comma separated",
        m?.target_group_ids.join(",") || "",
      );
    const l = node("label", "Public category", row),
      pub = node("input", undefined, l);
    pub.type = "checkbox";
    pub.checked = m?.public || false;
    button(row, "Save category", () => {
      const ids = groups.value.trim()
        ? groups.value.split(",").map((s) => Number(s.trim()))
        : [];
      if (ids.some((id) => !Number.isSafeInteger(id) || id < 1))
        throw new Error("Target groups must be positive integer IDs");
      return act({
        type: "map_category",
        source_id: s.id,
        category: {
          target_key: key.value,
          name: name.value,
          audience: s.audience,
          public: pub.checked,
          target_group_ids: ids,
        },
      });
    });
  }
  for (const { source: s, mapping: m } of data.authors) {
    const row = node("article", undefined, $("mappings"));
    node("h3", `Author ${s.name || s.id} (${s.id})`, row);
    const kind = node("select", undefined, row);
    kind.setAttribute("aria-label", "Identity mapping type");
    for (const value of ["placeholder", "existing"]) {
      const o = node("option", value, kind);
      o.value = value;
    }
    kind.value = m?.kind || "placeholder";
    const value = input(
      row,
      "Placeholder username or existing Discourse user ID",
      m?.username || m?.target_user_id || `discord_${s.id}`,
    );
    button(row, "Save author", () => {
      let identity = { kind: kind.value, username: value.value };
      if (kind.value === "existing") {
        const id = Number(value.value);
        if (!Number.isSafeInteger(id) || id < 1)
          throw new Error("Target user must be a positive integer ID");
        identity = { kind: "existing", target_user_id: id };
      }
      return act({ type: "map_identity", source_id: s.id, identity });
    });
  }
}
for (const [id, fn] of Object.entries({
  reload: load,
  undo: () => act({ type: "undo" }),
  export: async () => {
    $("notice").textContent = (
      await api("/api/export", {}, { "X-Plan-Revision": String(revision) })
    ).path;
  },
  prev: async () => {
    offset = Math.max(0, offset - 50);
    await load();
  },
  next: async () => {
    if (offset + topicPageCount < total) offset += topicPageCount;
    await load();
  },
  msgprev: async () => {
    messageOffset = Math.max(0, messageOffset - 50);
    await messages();
  },
  msgnext: async () => {
    if (messageOffset + messagePageCount < messageTotal)
      messageOffset += messagePageCount;
    await messages();
  },
  issueprev: async () => {
    issueOffset = Math.max(0, issueOffset - 50);
    await issues();
  },
  issuenext: async () => {
    if (issueOffset + issuePageCount < issueTotal)
      issueOffset += issuePageCount;
    await issues();
  },
  mapprev: async () => {
    mapOffset = Math.max(0, mapOffset - 50);
    await mappings();
  },
  mapnext: async () => {
    if (mapOffset + mapPageCount < mapTotal) mapOffset += mapPageCount;
    await mappings();
  },
  "chunk-message": () => {
    if (selected.size !== 1)
      throw new Error("Select exactly one original message to split");
    return act({
      type: "split_message",
      message_id: [...selected][0],
      max_chars: Number($("chunk-size").value),
    });
  },
  split: () =>
    act({ type: "move", message_ids: [...selected], target_topic_id: null }),
  move: () =>
    act({
      type: "move",
      message_ids: [...selected],
      target_topic_id: $("destination").value,
    }),
  merge: () =>
    act({
      type: "merge",
      topic_ids: [current?.id, $("destination").value],
      target_topic_id: $("destination").value,
    }),
  rename: () =>
    act({
      type: "rename",
      topic_id: current?.id,
      title: $("rename-title").value,
    }),
  confirm: () => act({ type: "confirm_topic", topic_id: current?.id }),
  exclude: () =>
    act({
      type: "exclude",
      message_ids: [...selected],
      reason: $("exclude-reason").value,
    }),
  approve: () =>
    act({
      type: "approve",
      target_id: $("target").value,
      reviewer: $("reviewer").value,
    }),
})) {
  $(id).onclick = () => safe(fn);
}
safe(async () => {
  if (!token)
    throw new Error("Open the session URL printed by the review command.");
  await load();
});
