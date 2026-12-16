"""A small fake Discord (gateway v9 with zlib-stream + the REST calls rusdcord uses).

Run: python3 -I fake_discord.py PORT LOGFILE
Control endpoints (for tests):
  POST /control/post        {"channel_id": "...", "content": "...", "author": "3"}  -> MESSAGE_CREATE from someone else
  POST /control/close?code=N   close every gateway socket with code N
  POST /control/op7            send op 7 RECONNECT
  POST /control/op9?resumable=false
  GET  /control/log            JSON list of everything received
  POST /control/dispatch       {"t": "CALL_CREATE", "d": {...}}  -> any dispatch to every client
  op 4 (voice state) answers with VOICE_STATE_UPDATE + VOICE_SERVER_UPDATE pointing at $FAKE_VOICE
    (default ws://127.0.0.1:8766, run tools/fake_voice there)
  op 18/20 (Go Live start / watch) answer with STREAM_CREATE + STREAM_SERVER_UPDATE pointing at $FAKE_STREAM
    (default ws://127.0.0.1:8768, run a second tools/fake_voice there); op 19 answers with STREAM_DELETE
  WS   /ra                      remote-auth (QR login) gateway; POST /control/ra_scan, /control/ra_approve, /control/ra_cancel drive it
"""
import asyncio, json, sys, time, zlib, itertools, os
from aiohttp import web, WSMsgType

PORT = int(sys.argv[1])
LOG = sys.argv[2]
IMG = open(sys.argv[3], "rb").read() if len(sys.argv) > 3 else b""
TOKEN = "fake-token-123"
BASE = f"http://127.0.0.1:{PORT}"

events = []  # received ops / REST calls, for assertions
def log(kind, **kw):
    e = {"t": time.time(), "kind": kind, **kw}
    events.append(e)
    with open(LOG, "a") as f:
        f.write(json.dumps(e, ensure_ascii=False) + "\n")

ids = itertools.count(1000)
def snow():
    return str(int(time.time() * 1000 - 1420070400000) << 22 | next(ids))

ME = {"id": "2", "username": "omar", "global_name": "عمر", "avatar": "me456", "email": "omar@example.com"}
USERS = [
    {"id": "3", "username": "ahmed", "global_name": "أحمد", "avatar": "a_abc123",
     "avatar_decoration_data": {"asset": "a_deco1", "sku_id": "1"},
     "collectibles": {"nameplate": {"asset": "nameplates/nameplates/twilight/", "palette": "violet", "label": "", "sku_id": "2"}},
     "primary_guild": {"identity_guild_id": "100", "identity_enabled": True, "tag": "RUST", "badge": "bdg1"}},
    {"id": "4", "username": "sara", "global_name": "Sara", "avatar": None},
]
GUILD = {
    "id": "100",
    "properties": {"name": "سيرفر الأصحاب", "owner_id": "3", "icon": "gicon1"},
    "emojis": [{"id": "777", "name": "ferris", "animated": False}, {"id": "778", "name": "fire_dance", "animated": True}],
    "roles": [{"id": "100", "permissions": str(1024 | 2048 | 65536), "color": 0, "position": 0},
              {"id": "200", "name": "Mods", "permissions": "0", "color": 0xE91E63, "position": 2},
              {"id": "201", "name": "Members", "permissions": "0", "color": 0, "position": 1, "colors": {"primary_color": 0x3BA55C, "secondary_color": 0x2B8A4A, "tertiary_color": None}}],
    "channels": [
        {"id": "110", "type": 4, "name": "عام", "position": 0},
        {"id": "111", "type": 0, "name": "الدردشة", "position": 0, "parent_id": "110", "last_message_id": "0"},
        {"id": "112", "type": 0, "name": "general-english", "position": 1, "parent_id": "110", "last_message_id": "0"},
        {"id": "113", "type": 2, "name": "Voice", "position": 2, "parent_id": "110"},
        {"id": "116", "type": 15, "name": "help-forum", "position": 3, "parent_id": "110"},
        # Everyone may read #rules but not write in it.
        {"id": "119", "type": 0, "name": "rules", "position": 4, "parent_id": "110", "last_message_id": "0",
         "permission_overwrites": [{"id": "100", "type": 0, "allow": "0", "deny": str(2048)}]},
        # Slowmode: one message every 30 seconds.
        {"id": "118", "type": 0, "name": "slow-chat", "position": 5, "parent_id": "110", "last_message_id": "0",
         "rate_limit_per_user": 30},
    ],
    "voice_states": [{"user_id": "3", "channel_id": "113", "session_id": "other", "self_mute": False, "self_deaf": False, "mute": False, "deaf": False}],
}
# Two more servers, kept in a server folder by the user's settings.
def small_guild(gid, name, chan):
    return {"id": gid, "properties": {"name": name, "owner_id": "3", "icon": None},
            "roles": [{"id": gid, "permissions": str(1024 | 2048 | 65536), "color": 0, "position": 0}],
            "channels": [{"id": chan, "type": 0, "name": "general", "position": 0, "last_message_id": "0"}]}
SIDE_GUILDS = [small_guild("300", "Rust Egypt", "310"), small_guild("301", "Gaming", "311")]
FOLDERS = [{"id": None, "guild_ids": ["100"]}, {"id": 9001, "name": "Side projects", "color": 0xE67E22, "guild_ids": ["300", "301"]}]
VOICE_ENDPOINT = os.environ.get("FAKE_VOICE", "ws://127.0.0.1:8766")
STREAM_ENDPOINT = os.environ.get("FAKE_STREAM", "ws://127.0.0.1:8768")
DM = {"id": "200", "type": 1, "recipient_ids": ["3"], "last_message_id": "0"}
GROUP = {"id": "201", "type": 3, "name": "Weekend plans", "recipient_ids": ["3", "4"], "last_message_id": "0"}
LINA = {"id": "5", "username": "lina", "global_name": "Lina", "avatar": None}
# Friends (type 1) and a friend request waiting for us (type 3).
RELATIONSHIPS = [{"id": "3", "type": 1, "user_id": "3"}, {"id": "4", "type": 1, "user_id": "4"}, {"id": "5", "type": 3, "user": LINA}]
PRESENCES = {"friends": [
    {"user_id": "3", "status": "online", "activities": [{"type": 0, "name": "Rust Analyzer"}]},
    {"user_id": "4", "status": "idle", "activities": [{"type": 4, "name": "Custom Status", "state": "brb, coffee"}]},
], "guilds": []}

def msg(channel, author, content, **extra):
    m = {"id": snow(), "channel_id": channel, "author": author, "content": content,
         "timestamp": time.strftime("%Y-%m-%dT%H:%M:%S+00:00", time.gmtime()), "edited_timestamp": None,
         "attachments": [], "embeds": [], "mentions": [], "mention_roles": [], "mention_everyone": False, "type": 0}
    m.update(extra)
    return m

A, S = USERS
history = {"111": [], "112": [], "200": [], "201": []}
history["111"] += [
    msg("111", A, "السلام عليكم يا جماعة 👋"),
    msg("111", S, "Hi all, this is plain English."),
    msg("111", A, "النهارده هنجرب rusdcord على Linux و Windows، الإصدار 0.1.0"),
    msg("111", A, f"<@2> شوف اللينك ده https://example.com/صفحة وقولي رأيك", mentions=[ME]),
    msg("111", S, "Picture test", attachments=[{"id": "9", "filename": "cat.png", "url": f"{BASE}/img/cat.png",
        "proxy_url": f"{BASE}/img/cat.png", "width": 800, "height": 600, "size": len(IMG), "content_type": "image/png"}]),
    msg("111", A, "مختلط: Rust هو أسرع language جربتها 100%", embeds=[{"title": "عنوان الـ embed", "description": "وصف بالعربي and English", "url": "https://example.com"}]),
    msg("111", S, "", sticker_items=[{"id": "888", "name": "Wave", "format_type": 1}]),
    msg("111", S, "", sticker_items=[{"id": "889", "name": "Dancing", "format_type": 3}]),
    msg("111", A, "guess", attachments=[{"id": "10", "filename": "SPOILER_ending.png", "url": f"{BASE}/img/ending.png",
        "proxy_url": f"{BASE}/img/ending.png", "width": 400, "height": 300, "size": len(IMG), "content_type": "image/png"}]),
    msg("111", S, "", message_reference={"type": 1, "channel_id": "112", "message_id": "1"},
        message_snapshots=[{"message": {"content": "a forwarded **tip**", "attachments": [], "embeds": []}}]),
    msg("111", A, "clip", attachments=[{"id": "11", "filename": "clip.mp4", "url": f"{BASE}/img/clip.mp4",
        "proxy_url": f"{BASE}/img/clip.mp4", "width": 640, "height": 360, "size": 123456, "content_type": "video/mp4"}]),
    # A bot's rich embed: colour stripe, author, fields side by side, footer.
    msg("111", S, "", embeds=[{"color": 0x57F287, "author": {"name": "Build Bot"}, "title": "Build passed",
        "description": "All checks are green.", "footer": {"text": "rusdcord CI"},
        "fields": [{"name": "Branch", "value": "main", "inline": True}, {"name": "Time", "value": "2m 10s", "inline": True},
                   {"name": "Notes", "value": "Nothing to report.", "inline": False}]}]),
]
for i in range(60):
    history["112"].append(msg("112", S, f"older english message number {i}"))
# A thread started from one of those messages, with two replies in it.
THREAD = {"id": "115", "type": 11, "name": "rust-help", "parent_id": "112", "guild_id": "100", "message_count": 2, "last_message_id": "0"}
history["112"][-1]["thread"] = THREAD
history["115"] = [msg("115", A, "how do I borrow this twice?"), msg("115", S, "use a RefCell, or clone it")]
THREAD["last_message_id"] = history["115"][-1]["id"]
GUILD["threads"] = [THREAD]
# A post in the forum channel, with its opening message.
FORUM_POSTS = [{"id": "117", "type": 11, "name": "How do I install on Windows?", "parent_id": "116", "guild_id": "100",
                "owner_id": "3", "message_count": 3, "last_message_id": "0"}]
history["117"] = [msg("117", A, "I tried winget but it says no package found")]
history["200"] += [msg("200", A, "إزيك يا عمر؟")]
# A poll in the group, open for a day, with a vote from someone else.
history["201"] += [msg("201", S, "", poll={
    "question": {"text": "Pizza or koshary?"},
    "answers": [{"answer_id": 1, "poll_media": {"text": "Pizza"}}, {"answer_id": 2, "poll_media": {"text": "كشري", "emoji": {"id": None, "name": "🍝"}}}],
    "expiry": time.strftime("%Y-%m-%dT%H:%M:%S+00:00", time.gmtime(time.time() + 86400)),
    "allow_multiselect": False, "layout_type": 1,
    "results": {"is_finalized": False, "answer_counts": [{"id": 2, "count": 1, "me_voted": False}]}})]
# Formatting, reactions, big emoji and a reply, for the chat view.
_fmt = msg("112", A, "**bold** *italic* __under__ ~~strike~~ `code` ||secret|| and **عربي غامق**",
           reactions=[{"count": 2, "me": True, "emoji": {"id": None, "name": "👍"}},
                      {"count": 1, "me": False, "emoji": {"id": "777", "name": "party", "animated": False}}])
history["112"] += [
    _fmt,
    msg("112", S, "# Heading\n> quoted line\n- a point\n-# small print\n```rust\nfn main() {}\n```"),
    msg("112", A, "<:party:777> <:party:777>"),
    msg("112", S, "Replying to that", referenced_message=_fmt, message_reference={"message_id": _fmt["id"], "channel_id": "112"}),
]
for ch, lst in history.items():
    for c in GUILD["channels"]:
        if c["id"] == ch:
            c["last_message_id"] = lst[-1]["id"]
    if ch == "200":
        DM["last_message_id"] = lst[-1]["id"]

class Conn:
    def __init__(self, ws):
        self.ws = ws
        self.z = zlib.compressobj()
        self.seq = 0
        self.session = None
        self.split = True

    async def send(self, obj):
        data = json.dumps(obj, ensure_ascii=False).encode()
        out = self.z.compress(data) + self.z.flush(zlib.Z_SYNC_FLUSH)
        if self.split and len(out) > 64:
            # First big payload goes in two frames to exercise reassembly.
            self.split = False
            h = len(out) // 2
            await self.ws.send_bytes(out[:h])
            await self.ws.send_bytes(out[h:])
        else:
            await self.ws.send_bytes(out)

sessions = {}  # session_id -> {"seq": n, "buffer": [payloads]}
voice_joined = {}  # session_id -> voice channel id
conns = set()

async def dispatch_all(t, d):
    for sid, s in sessions.items():
        s["seq"] += 1
        p = {"op": 0, "t": t, "s": s["seq"], "d": d}
        s["buffer"].append(p)
        s["buffer"] = s["buffer"][-500:]
    for c in list(conns):
        if c.session:
            for p in sessions[c.session]["buffer"][::-1]:
                if p["t"] == t and p["d"] is d:
                    try:
                        await c.send(p)
                    except Exception:
                        pass
                    break

async def gateway(request):
    ws = web.WebSocketResponse(heartbeat=None)
    await ws.prepare(request)
    log("ws_open", query=dict(request.query))
    c = Conn(ws)
    conns.add(c)
    await c.send({"op": 10, "d": {"heartbeat_interval": 3000}})
    try:
        async for m in ws:
            if m.type != WSMsgType.TEXT:
                continue
            p = json.loads(m.data)
            op = p.get("op")
            log("op", op=op, d=(p.get("d") if op != 2 else {"token": p["d"].get("token"), "capabilities": p["d"].get("capabilities")}))
            if op == 1:
                await c.ws.send_bytes(c.z.compress(b'{"op":11}') + c.z.flush(zlib.Z_SYNC_FLUSH))
            elif op == 2:
                if p["d"].get("token") != TOKEN:
                    await ws.close(code=4004, message=b"Authentication failed")
                    break
                sid = "sess-" + snow()
                sessions[sid] = {"seq": 1, "buffer": []}
                c.session = sid
                ready = {"session_id": sid, "resume_gateway_url": f"ws://127.0.0.1:{PORT}/resume",
                         "user": ME, "users": USERS, "guilds": [GUILD, *SIDE_GUILDS], "private_channels": [DM, GROUP],
                         "relationships": RELATIONSHIPS,
                         "read_state": {"entries": [{"id": "111", "last_message_id": history["111"][1]["id"], "mention_count": 1}], "version": 1},
                         "user_guild_settings": {"entries": [], "version": 0},
                         "merged_members": [[{"user_id": "2", "roles": []}]],
                         "user_settings": {"status": "idle", "guild_folders": FOLDERS}}
                await c.send({"op": 0, "t": "READY", "s": 1, "d": ready})
                sessions[sid]["seq"] += 1
                await c.send({"op": 0, "t": "READY_SUPPLEMENTAL", "s": sessions[sid]["seq"], "d": {"merged_presences": PRESENCES}})
            elif op == 8:
                roles = {"3": ["200", "201"], "4": ["201"], "2": []}
                users = {"2": ME, "3": A, "4": S}
                ids = p["d"].get("user_ids", [])
                members = [{"user": users[i], "roles": roles[i], "nick": None} for i in ids if i in users]
                ss = sessions[c.session]
                ss["seq"] += 1
                await c.send({"op": 0, "t": "GUILD_MEMBERS_CHUNK", "s": ss["seq"], "d": {"guild_id": "100", "members": members, "chunk_index": 0, "chunk_count": 1}})
            elif op == 37:
                # The member list of the channel asked for: a hoisted role,
                # then online, then offline, as Discord groups it.
                # Presences match READY_SUPPLEMENTAL's, as Discord's would.
                acts = {p["user_id"]: p["activities"] for p in PRESENCES["friends"]}
                def m(u, roles, status):
                    return {"member": {"user": u, "roles": roles, "presence": {"status": status, "activities": acts.get(u["id"], [])}}}
                items = [{"group": {"id": "200", "count": 1}}, m(A, ["200", "201"], "online"),
                         {"group": {"id": "online", "count": 2}}, m(ME, [], "online"), m(S, ["201"], "idle"),
                         {"group": {"id": "offline", "count": 1}}, m(LINA, [], "offline")]
                for gid in p["d"].get("subscriptions", {}):
                    ss = sessions[c.session]
                    ss["seq"] += 1
                    await c.send({"op": 0, "t": "GUILD_MEMBER_LIST_UPDATE", "s": ss["seq"], "d": {
                        "guild_id": gid, "id": "everyone", "member_count": 4, "online_count": 3,
                        "groups": [{"id": "200", "count": 1}, {"id": "online", "count": 2}, {"id": "offline", "count": 1}],
                        "ops": [{"op": "SYNC", "range": [0, 99], "items": items}]}})
            elif op == 4:
                d = p["d"]
                ss = sessions[c.session]
                vs = {"guild_id": d.get("guild_id"), "channel_id": d.get("channel_id"), "user_id": "2", "session_id": c.session,
                      "self_mute": d.get("self_mute", False), "self_deaf": d.get("self_deaf", False), "mute": False, "deaf": False,
                      "member": {"user": ME, "roles": []}}
                ss["seq"] += 1
                await c.send({"op": 0, "t": "VOICE_STATE_UPDATE", "s": ss["seq"], "d": vs})
                if d.get("channel_id") and not voice_joined.get(c.session) == d.get("channel_id"):
                    voice_joined[c.session] = d.get("channel_id")
                    ss["seq"] += 1
                    await c.send({"op": 0, "t": "VOICE_SERVER_UPDATE", "s": ss["seq"], "d": {"token": "voice-token", "guild_id": d.get("guild_id"),
                                  **({} if d.get("guild_id") else {"channel_id": d.get("channel_id")}), "endpoint": VOICE_ENDPOINT}})
                elif not d.get("channel_id"):
                    voice_joined.pop(c.session, None)
            elif op in (18, 19, 20, 22):
                d = p["d"]
                ss = sessions[c.session]
                async def out(t, data):
                    ss["seq"] += 1
                    await c.send({"op": 0, "t": t, "s": ss["seq"], "d": data})
                if op == 18:
                    key = (f"guild:{d['guild_id']}:" if d.get("guild_id") else "call:") + f"{d['channel_id']}:2"
                elif op == 22:
                    continue
                else:
                    key = d["stream_key"]
                def me_streaming(on):
                    parts = key.split(":")
                    return {"guild_id": parts[1] if parts[0] == "guild" else None, "channel_id": parts[-2], "user_id": "2",
                            "session_id": c.session, "self_mute": False, "self_deaf": False, "mute": False, "deaf": False, "self_stream": on}
                if op == 19:
                    await out("STREAM_DELETE", {"stream_key": key, "reason": "user_requested", "unavailable": False})
                    if key.endswith(":2"):
                        await out("VOICE_STATE_UPDATE", me_streaming(False))
                    continue
                if op == 18:
                    await out("VOICE_STATE_UPDATE", me_streaming(True))
                await out("STREAM_CREATE", {"stream_key": key, "rtc_server_id": "999", "region": "fake", "viewer_ids": [], "paused": op == 18})
                await out("STREAM_SERVER_UPDATE", {"stream_key": key, "token": "voice-token", "endpoint": STREAM_ENDPOINT, "guild_id": None})
            elif op == 6:
                sid = p["d"].get("session_id")
                if p["d"].get("token") != TOKEN or sid not in sessions:
                    await c.send({"op": 9, "d": False})
                    continue
                c.session = sid
                last = p["d"].get("seq") or 0
                missed = [x for x in sessions[sid]["buffer"] if x["s"] > last]
                log("resume", session=sid, seq=last, replay=len(missed))
                for x in missed:
                    await c.send(x)
                sessions[sid]["seq"] += 1
                await c.send({"op": 0, "t": "RESUMED", "s": sessions[sid]["seq"], "d": {}})
    finally:
        conns.discard(c)
        log("ws_close", code=ws.close_code)
    return ws

def auth(request):
    if request.headers.get("Authorization") != TOKEN:
        raise web.HTTPUnauthorized(text='{"message": "401: Unauthorized", "code": 0}', content_type="application/json")
    if not request.headers.get("X-Super-Properties"):
        raise web.HTTPBadRequest(text='{"message":"no super props"}')

async def pin(request):
    auth(request)
    ch, mid = request.match_info["ch"], request.match_info["mid"]
    log("rest_pin", method=request.method, channel=ch, message=mid)
    for m in history.get(ch, []):
        if m["id"] == mid:
            m["pinned"] = request.method == "PUT"
    return web.Response(status=204)


async def get_messages(request):
    auth(request)
    ch = request.match_info["ch"]
    lst = history.get(ch, [])
    before = request.query.get("before")
    limit = int(request.query.get("limit", 50))
    if before:
        lst = [m for m in lst if int(m["id"]) < int(before)]
    out = lst[-limit:][::-1]
    log("rest", path=request.path, query=dict(request.query), n=len(out))
    return web.json_response(out)

async def get_pins(request):
    auth(request)
    lst = history.get(request.match_info["ch"], [])
    log("rest", path=request.path)
    return web.json_response(lst[:1])

async def search(request):
    # Discord's search: newest first, each hit wrapped in its own list.
    auth(request)
    q = request.query.get("content", "").lower()
    chans = [request.match_info["ch"]] if "ch" in request.match_info else list(history)
    hits = [m for c in chans for m in history.get(c, []) if q and q in m.get("content", "").lower()]
    hits.sort(key=lambda m: int(m["id"]), reverse=True)
    log("rest_search", path=request.path, content=q, n=len(hits))
    return web.json_response({"total_results": len(hits), "messages": [[m] for m in hits[:25]]})

async def poll_vote(request):
    auth(request)
    ch, mid = request.match_info["ch"], request.match_info["mid"]
    picks = [int(a) for a in (await request.json()).get("answer_ids", [])]
    log("rest_poll", channel=ch, message=mid, answers=picks)
    m = find(ch, mid)
    counts = m["poll"]["results"]["answer_counts"]
    for a in m["poll"]["answers"]:
        c = next((c for c in counts if c["id"] == a["answer_id"]), None)
        was, now = bool(c and c["me_voted"]), a["answer_id"] in picks
        if was == now:
            continue
        if not c:
            c = {"id": a["answer_id"], "count": 0, "me_voted": False}
            counts.append(c)
        c["me_voted"], c["count"] = now, c["count"] + (1 if now else -1)
        await dispatch_all("MESSAGE_POLL_VOTE_ADD" if now else "MESSAGE_POLL_VOTE_REMOVE",
                           {"user_id": ME["id"], "channel_id": ch, "message_id": mid, "answer_id": a["answer_id"]})
    return web.Response(status=204)

async def mentions(request):
    auth(request)
    hits = [m for lst in history.values() for m in lst if any(u.get("id") == "2" for u in m.get("mentions", [])) or "<@2>" in m.get("content", "")]
    hits.sort(key=lambda m: int(m["id"]), reverse=True)
    log("rest_mentions", n=len(hits))
    return web.json_response(hits[:25])

async def relationship(request):
    auth(request)
    body = await request.json() if request.can_read_body else None
    log("rest_relationship", path=request.path, method=request.method, body=body)
    return web.Response(status=204)

async def open_dm(request):
    auth(request)
    body = await request.json()
    log("rest", path=request.path, body=body)
    uid = body.get("recipient_id") or (body.get("recipients") or [""])[0]
    return web.json_response({"id": "200" if uid == "3" else "202", "type": 1, "recipient_ids": [uid]})

async def post_message(request):
    auth(request)
    ch = request.match_info["ch"]
    body = await request.json()
    log("rest", path=request.path, body=body)
    content = body.get("content", "")
    if len(content) > 2000:
        return web.json_response({"message": "Invalid Form Body", "code": 50035}, status=400)
    extra = {}
    ref = (body.get("message_reference") or {}).get("message_id")
    if ref and body["message_reference"].get("type") == 1:
        # A forward: Discord copies the original into message_snapshots.
        target = find(body["message_reference"]["channel_id"], ref) or {}
        extra = {"message_reference": body["message_reference"], "message_snapshots": [{"message": {
            "content": target.get("content", ""), "attachments": target.get("attachments", []), "embeds": []}}]}
    elif ref:
        target = find(ch, ref)
        if target:
            extra = {"referenced_message": target, "message_reference": body["message_reference"], "type": 19}
    m = msg(ch, ME, content, nonce=body.get("nonce"), **extra)
    history.setdefault(ch, []).append(m)
    await asyncio.sleep(0.3)
    await dispatch_all("MESSAGE_CREATE", m)
    return web.json_response(m)

async def post_message_multipart(request):
    """Messages with a file (multipart/form-data with payload_json + files[0])."""
    auth(request)
    ch = request.match_info["ch"]
    reader = await request.multipart()
    payload, files = {}, []
    async for part in reader:
        if part.name == "payload_json":
            payload = json.loads(await part.text())
        else:
            data = await part.read()
            UPLOADS[part.filename] = (data, part.headers.get("Content-Type") or "application/octet-stream")
            files.append({"field": part.name, "filename": part.filename, "size": len(data),
                          "content_type": part.headers.get("Content-Type"), "text": data.decode("utf-8", "replace")})
    # A file whose name starts with "slow" waits a while for its answer, so
    # the upload bar and its cancel can be seen. A client that cancels has
    # hung up by then, and nothing is posted.
    if any(f["filename"].startswith("slow") for f in files):
        await asyncio.sleep(3)
        if request.transport is None or request.transport.is_closing():
            log("upload_cancelled", path=request.path)
            return web.Response(status=499)
    log("rest_upload", path=request.path, payload=payload, files=[{k: v for k, v in f.items() if k != "text"} for f in files],
        text_head=files[0]["text"][:80] if files else None, text_len=len(files[0]["text"]) if files else 0)
    meta = payload.get("attachments") or []
    atts = []
    for i, f in enumerate(files):
        a = {"id": snow(), "filename": f["filename"], "url": f"{BASE}/file/{f['filename']}", "proxy_url": f"{BASE}/file/{f['filename']}",
             "size": f["size"], "content_type": f["content_type"]}
        if i < len(meta):
            for k in ("duration_secs", "waveform"):
                if k in meta[i]:
                    a[k] = meta[i][k]
        atts.append(a)
    m = msg(ch, ME, payload.get("content", ""), nonce=payload.get("nonce"), attachments=atts)
    history.setdefault(ch, []).append(m)
    await dispatch_all("MESSAGE_CREATE", m)
    return web.json_response(m)

async def post_any_message(request):
    if request.content_type.startswith("multipart/"):
        return await post_message_multipart(request)
    return await post_message(request)

def find(ch, mid):
    return next((m for m in history.get(ch, []) if m["id"] == mid), None)

async def edit_message(request):
    auth(request)
    ch, mid = request.match_info["ch"], request.match_info["mid"]
    body = await request.json()
    log("rest_edit", path=request.path, body=body)
    m = find(ch, mid)
    if not m or m["author"]["id"] != ME["id"]:
        return web.json_response({"message": "Cannot edit a message authored by another user", "code": 50005}, status=403)
    m["content"] = body.get("content", m["content"])
    m["edited_timestamp"] = time.strftime("%Y-%m-%dT%H:%M:%S+00:00", time.gmtime())
    await dispatch_all("MESSAGE_UPDATE", m)
    return web.json_response(m)

async def delete_message(request):
    auth(request)
    ch, mid = request.match_info["ch"], request.match_info["mid"]
    log("rest_delete", path=request.path)
    m = find(ch, mid)
    if not m:
        return web.json_response({"message": "Unknown Message", "code": 10008}, status=404)
    history[ch].remove(m)
    await dispatch_all("MESSAGE_DELETE", {"id": mid, "channel_id": ch})
    return web.Response(status=204)

async def reaction(request):
    auth(request)
    ch, mid, raw = request.match_info["ch"], request.match_info["mid"], request.match_info["emoji"]
    add = request.method == "PUT"
    log("rest_reaction", path=request.path, emoji=raw, add=add)
    name, _, eid = raw.partition(":")
    emoji = {"id": eid or None, "name": name}
    m = find(ch, mid)
    if not m:
        return web.json_response({"message": "Unknown Message", "code": 10008}, status=404)
    rs = m.setdefault("reactions", [])
    r = next((r for r in rs if (r["emoji"].get("id") or r["emoji"]["name"]) == (eid or name)), None)
    if add and not (r and r["me"]):
        if r:
            r["count"] += 1; r["me"] = True
        else:
            rs.append({"count": 1, "me": True, "emoji": emoji})
    elif not add and r and r["me"]:
        r["count"] -= 1; r["me"] = False
        if r["count"] == 0:
            rs.remove(r)
    await dispatch_all("MESSAGE_REACTION_ADD" if add else "MESSAGE_REACTION_REMOVE",
                       {"user_id": ME["id"], "channel_id": ch, "message_id": mid, "emoji": emoji})
    return web.Response(status=204)

async def reactors(request):
    """Who reacted: ME first when the message says so, then the other fake users up to the count."""
    auth(request)
    ch, mid, raw = request.match_info["ch"], request.match_info["mid"], request.match_info["emoji"]
    log("rest_reactors", path=request.path, emoji=raw)
    name, _, eid = raw.partition(":")
    m = find(ch, mid)
    r = m and next((r for r in m.get("reactions", []) if (r["emoji"].get("id") or r["emoji"]["name"]) == (eid or name)), None)
    if not r:
        return web.json_response([])
    who = ([ME] if r["me"] else []) + USERS
    return web.json_response(who[: min(r["count"], int(request.query.get("limit", "3")))])

async def typing(request):
    auth(request)
    log("rest_typing", path=request.path)
    return web.Response(status=204)

async def ack(request):
    auth(request)
    body = await request.json() if request.can_read_body else {}
    log("rest", path=request.path, body=body)
    await dispatch_all("MESSAGE_ACK", {"channel_id": request.match_info["ch"], "message_id": request.match_info["mid"],
                                       "mention_count": body.get("mention_count", 0), "manual": body.get("manual", False), "version": 1})
    return web.json_response({"token": None})

def gif_item(name):
    return {"id": name, "title": name, "url": f"https://tenor.com/view/{name}", "src": f"{BASE}/img/{name}.mp4",
            "gif_src": f"{BASE}/img/{name}.gif", "preview": f"{BASE}/img/gif-{name}.png", "width": 220, "height": 160}

async def gifs(request):
    auth(request)
    q = request.query.get("q")
    log("rest_gifs", q=q)
    names = [f"cat-{i}" for i in range(4)] if q and "cat" in q else ([] if q else [f"trend-{i}" for i in range(5)])
    return web.json_response([gif_item(n) for n in names])

async def ack_bulk(request):
    auth(request)
    body = await request.json()
    log("rest_ack_bulk", read=[s["channel_id"] for s in body.get("read_states", [])])
    return web.Response(status=204)

async def guild_settings(request):
    auth(request)
    body = await request.json()
    log("rest_guild_settings", guild=request.match_info["g"], body=body)
    return web.json_response({"guild_id": None, "muted": body.get("muted", False), "channel_overrides": []})

async def forum_search(request):
    auth(request)
    ch = request.match_info["ch"]
    log("rest_forum_search", channel=ch, q=request.query_string)
    posts = [p for p in FORUM_POSTS if p["parent_id"] == ch]
    firsts = [history[p["id"]][0] for p in posts if history.get(p["id"])]
    return web.json_response({"threads": posts, "first_messages": firsts, "total_results": len(posts), "has_more": False})

async def forum_post(request):
    auth(request)
    ch = request.match_info["ch"]
    b = await request.json()
    log("rest_forum_post", channel=ch, body=b)
    t = {"id": snow(), "type": 11, "name": b["name"], "parent_id": ch, "guild_id": "100", "owner_id": "2", "message_count": 1, "last_message_id": "0"}
    first = msg(t["id"], ME, b["message"]["content"])
    t["last_message_id"] = first["id"]
    history[t["id"]] = [first]
    FORUM_POSTS.insert(0, t)
    await dispatch_all("THREAD_CREATE", t)
    return web.json_response(t)

async def close_channel(request):
    auth(request)
    ch = request.match_info["ch"]
    log("rest_close_dm", channel=ch)
    await dispatch_all("CHANNEL_DELETE", {"id": ch, "type": 1})
    return web.json_response({"id": ch, "type": 1})

async def login(request):
    body = await request.json()
    log("rest", path=request.path, login=body.get("login"))
    if body.get("login") == "mfa@example.com":
        return web.json_response({"mfa": True, "ticket": "tick-1", "totp": True})
    if body.get("login") == "ok@example.com" and body.get("password") == "pw":
        return web.json_response({"token": TOKEN, "user_id": "2"})
    return web.json_response({"message": "Invalid Form Body", "code": 50035}, status=400)

async def mfa(request):
    body = await request.json()
    log("rest", path=request.path)
    if body.get("ticket") == "tick-1" and body.get("code") == "123456":
        return web.json_response({"token": TOKEN})
    return web.json_response({"message": "Invalid two-factor code", "code": 60008}, status=400)

async def avatar(request):
    log("cdn_avatar", user=request.match_info["uid"], file=request.match_info["file"], q=request.query_string)
    # An "a_" hash is an animated picture; Discord sends the animation only
    # when asked with animated=true, otherwise the first frame.
    if request.match_info["file"].startswith("a_") and "animated=true" in request.query_string:
        return web.Response(body=png("anim_avatar.webp"), content_type="image/webp")
    return web.Response(body=IMG, content_type="image/png")

def png(name):
    with open(os.path.join(os.path.dirname(os.path.abspath(__file__)), name), "rb") as f:
        return f.read()

async def cdn_file(request):
    path = request.path
    log("cdn", path=path, q=request.query_string)
    if "decoration" in path and "/a_" in path and "passthrough=true" in request.query_string:
        return web.Response(body=png("deco_anim.png"), content_type="image/png")
    name = "deco.png" if "decoration" in path else "plate.png" if "collectibles" in path else "badge.png" if "guild-tag" in path else "defav.png"
    return web.Response(body=png(name), content_type="image/png")

async def img(request):
    log("img", path=request.path, query=dict(request.query), bytes=len(IMG))
    return web.Response(body=IMG, content_type="image/png")

async def c_post(request):
    b = await request.json()
    author = {"3": A, "4": S}.get(str(b.get("author", "3")), A)
    m = msg(b["channel_id"], author, b["content"], mentions=[ME] if "<@2>" in b["content"] else [])
    if b.get("image"):
        m["attachments"] = [{"id": snow(), "filename": "pic.png", "url": f"{BASE}/img/{b['image']}.png",
            "proxy_url": f"{BASE}/img/{b['image']}.png", "width": 1920, "height": 1080, "size": len(IMG), "content_type": "image/png"}]
    history.setdefault(b["channel_id"], []).append(m)
    await dispatch_all("MESSAGE_CREATE", m)
    return web.json_response(m)

async def c_close(request):
    code = int(request.query.get("code", 4000))
    for c in list(conns):
        await c.ws.close(code=code)
    return web.json_response({"closed": True})

async def c_op7(request):
    for c in list(conns):
        await c.send({"op": 7, "d": None})
    return web.json_response({"ok": True})

async def c_op9(request):
    r = request.query.get("resumable", "false") == "true"
    for c in list(conns):
        await c.send({"op": 9, "d": r})
    return web.json_response({"ok": True})

async def c_log(request):
    return web.json_response(events)

# ---------- remote auth (QR login), protocol v2 ----------
# FAKE_RA_PROOF=nonce|proof|any picks which nonce-proof shape the fake accepts.
import os, base64, hashlib
RA_PROOF = os.environ.get("FAKE_RA_PROOF", "any")
ra = {"ws": None, "key": None}

def b64u(b):
    return base64.urlsafe_b64encode(b).rstrip(b"=").decode()

def ra_encrypt(data):
    from cryptography.hazmat.primitives.asymmetric import padding
    from cryptography.hazmat.primitives import hashes
    return base64.b64encode(ra["key"].encrypt(data, padding.OAEP(mgf=padding.MGF1(hashes.SHA256()), algorithm=hashes.SHA256(), label=None))).decode()

async def remote_auth(request):
    from cryptography.hazmat.primitives.serialization import load_der_public_key
    log("ra_connect", origin=request.headers.get("Origin"))
    ws = web.WebSocketResponse()
    await ws.prepare(request)
    ra["ws"] = ws
    await ws.send_json({"op": "hello", "heartbeat_interval": 41250, "timeout_ms": 120000})
    nonce = os.urandom(32)
    spki = None
    async for m in ws:
        if m.type != WSMsgType.TEXT:
            continue
        d = json.loads(m.data)
        op = d.get("op")
        log("ra_" + str(op), **{k: v for k, v in d.items() if k != "op" and k != "encoded_public_key"})
        if op == "init":
            spki = base64.b64decode(d["encoded_public_key"])
            ra["key"] = load_der_public_key(spki)
            await ws.send_json({"op": "nonce_proof", "encrypted_nonce": ra_encrypt(nonce)})
        elif op == "nonce_proof":
            ok_nonce = d.get("nonce") == b64u(nonce)
            ok_proof = d.get("proof") == b64u(hashlib.sha256(nonce).digest())
            ok = ok_nonce if RA_PROOF == "nonce" else ok_proof if RA_PROOF == "proof" else (ok_nonce or ok_proof)
            if not ok:
                await ws.close(code=4002)
                break
            await ws.send_json({"op": "pending_remote_init", "fingerprint": b64u(hashlib.sha256(spki).digest())})
        elif op == "heartbeat":
            await ws.send_json({"op": "heartbeat_ack"})
    ra["ws"] = None
    return ws

async def c_ra_scan(request):
    await ra["ws"].send_json({"op": "pending_ticket", "encrypted_user_payload": ra_encrypt(b"1:0:0:omar")})
    return web.json_response({"ok": True})

async def c_ra_approve(request):
    ws = ra["ws"]
    await ws.send_json({"op": "pending_login", "ticket": "ticket-1"})
    await ws.close(code=1000)
    return web.json_response({"ok": True})

async def c_ra_cancel(request):
    ws = ra["ws"]
    await ws.send_json({"op": "cancel"})
    await ws.close(code=1000)
    return web.json_response({"ok": True})

UPLOADS = {}

async def uploaded_file(request):
    name = request.match_info["name"]
    log("file", name=name)
    data, mime = UPLOADS.get(name, (IMG, "image/png"))
    return web.Response(body=data, content_type=mime)

async def guild_icon(request):
    log("cdn_icon", guild=request.match_info["g"], file=request.match_info["file"], q=request.query_string)
    return web.Response(body=png("guild_icon.png"), content_type="image/png")

async def user_settings(request):
    auth(request)
    body = await request.json()
    log("rest_settings", body=body)
    return web.json_response(body)

QUESTS = [
    {"id": "900", "config": {"expires_at": "2027-01-15T00:00:00+00:00",
        "messages": {"quest_name": "Rust Forge Quest", "game_title": "Rust Forge", "game_publisher": "Ferris Games"},
        "task_config": {"tasks": {"PLAY_ON_DESKTOP": {"target": 900}}},
        "rewards_config": {"rewards": [{"messages": {"name": "700 Orbs"}}]},
        "assets": {"hero": "hero.png"}},
     "user_status": None},
    {"id": "901", "config": {"expires_at": "2027-01-02T00:00:00+00:00",
        "messages": {"quest_name": "Night Drive", "game_title": "Night Drive", "game_publisher": "Neon"},
        "task_config": {"tasks": {"WATCH_VIDEO": {"target": 300}}},
        "rewards_config": {"rewards": [{"messages": {"name": "Avatar Decoration"}}]},
        "assets": {"hero": "hero.png"}},
     "user_status": {"enrolled_at": "2026-12-10T00:00:00+00:00", "progress": {"WATCH_VIDEO": {"value": 120}}}},
]

async def quests(request):
    auth(request)
    log("rest", path=request.path)
    return web.json_response({"quests": QUESTS})

async def quest_enroll(request):
    auth(request)
    body = await request.json()
    qid = request.match_info["id"]
    log("rest_enroll", quest=qid, body=body)
    for q in QUESTS:
        if q["id"] == qid:
            q["user_status"] = {"enrolled_at": "2026-12-12T00:00:00+00:00", "progress": {}}
    return web.json_response({"ok": True})

async def quest_asset(request):
    log("cdn_quest", path=request.path)
    return web.Response(body=png("plate.png"), content_type="image/png")

async def call_ring(request):
    auth(request)
    log("rest_ring", channel=request.match_info["ch"], body=await request.json())
    return web.Response(status=204)

async def stop_ringing(request):
    auth(request)
    log("rest_stop_ringing", channel=request.match_info["ch"], body=await request.json())
    return web.Response(status=204)

async def c_dispatch(request):
    """POST /control/dispatch {"t": "...", "d": {...}}: send any dispatch to every client."""
    body = await request.json()
    await dispatch_all(body["t"], body["d"])
    return web.json_response({"ok": True})

async def ra_login(request):
    body = await request.json()
    log("rest_ra_login", ticket=body.get("ticket"))
    if body.get("ticket") != "ticket-1":
        return web.json_response({"message": "bad ticket"}, status=400)
    return web.json_response({"encrypted_token": ra_encrypt(TOKEN.encode())})

app = web.Application(client_max_size=50 * 1024 * 1024)
app.router.add_get("/", gateway)
app.router.add_get("/resume", gateway)
app.router.add_get("/resume/", gateway)
app.router.add_get("/api/v9/channels/{ch}/messages", get_messages)
app.router.add_post("/api/v9/channels/{ch}/messages", post_any_message)
app.router.add_post("/api/v9/channels/{ch}/messages/{mid}/ack", ack)
app.router.add_patch("/api/v9/channels/{ch}/messages/{mid}", edit_message)
app.router.add_delete("/api/v9/channels/{ch}/messages/{mid}", delete_message)
app.router.add_put("/api/v9/channels/{ch}/messages/{mid}/reactions/{emoji}/@me", reaction)
app.router.add_delete("/api/v9/channels/{ch}/messages/{mid}/reactions/{emoji}/@me", reaction)
app.router.add_get("/api/v9/channels/{ch}/messages/{mid}/reactions/{emoji}", reactors)
app.router.add_post("/api/v9/channels/{ch}/typing", typing)
app.router.add_get("/api/v9/channels/{ch}/pins", get_pins)
app.router.add_get("/api/v9/guilds/{g}/messages/search", search)
app.router.add_get("/api/v9/users/@me/mentions", mentions)
app.router.add_put("/api/v9/channels/{ch}/polls/{mid}/answers/@me", poll_vote)
app.router.add_get("/api/v9/channels/{ch}/messages/search", search)
app.router.add_put("/api/v9/channels/{ch}/pins/{mid}", pin)
app.router.add_delete("/api/v9/channels/{ch}/pins/{mid}", pin)
app.router.add_put("/api/v9/users/@me/relationships/{uid}", relationship)
app.router.add_delete("/api/v9/users/@me/relationships/{uid}", relationship)
app.router.add_post("/api/v9/users/@me/channels", open_dm)
app.router.add_post("/api/v9/users/@me/relationships", relationship)
app.router.add_post("/api/v9/auth/login", login)
app.router.add_post("/api/v9/read-states/ack-bulk", ack_bulk)
app.router.add_get("/api/v9/gifs/trending-gifs", gifs)
app.router.add_get("/api/v9/gifs/search", gifs)
app.router.add_patch("/api/v9/users/@me/guilds/{g}/settings", guild_settings)
app.router.add_delete("/api/v9/channels/{ch}", close_channel)
app.router.add_get("/api/v9/channels/{ch}/threads/search", forum_search)
app.router.add_post("/api/v9/channels/{ch}/threads", forum_post)
app.router.add_post("/api/v9/auth/mfa/totp", mfa)
app.router.add_get("/img/{name}", img)
app.router.add_get("/file/{name}", uploaded_file)
app.router.add_get("/icons/{g}/{file}", guild_icon)
app.router.add_patch("/api/v9/users/@me/settings", user_settings)
app.router.add_get("/api/v9/quests/@me", quests)
app.router.add_post("/api/v9/quests/{id}/enroll", quest_enroll)
app.router.add_get("/quests/{id}/{file}", quest_asset)
app.router.add_get("/avatars/{uid}/{file}", avatar)
app.router.add_get("/avatar-decoration-presets/{file}", cdn_file)
app.router.add_get("/assets/collectibles/{tail:.*}", cdn_file)
app.router.add_get("/guild-tag-badges/{g}/{file}", cdn_file)
app.router.add_get("/embed/avatars/{file}", cdn_file)
app.router.add_get("/emojis/{file}", cdn_file)
app.router.add_get("/stickers/{file}", cdn_file)
app.router.add_post("/control/post", c_post)
app.router.add_post("/control/dispatch", c_dispatch)
app.router.add_post("/api/v9/channels/{ch}/call/ring", call_ring)
app.router.add_post("/api/v9/channels/{ch}/call/stop-ringing", stop_ringing)
app.router.add_post("/control/close", c_close)
app.router.add_post("/control/op7", c_op7)
app.router.add_post("/control/op9", c_op9)
app.router.add_get("/control/log", c_log)
app.router.add_get("/ra", remote_auth)
app.router.add_post("/control/ra_scan", c_ra_scan)
app.router.add_post("/control/ra_approve", c_ra_approve)
app.router.add_post("/control/ra_cancel", c_ra_cancel)
app.router.add_post("/api/v9/users/@me/remote-auth/login", ra_login)
web.run_app(app, host="127.0.0.1", port=PORT, print=None)
