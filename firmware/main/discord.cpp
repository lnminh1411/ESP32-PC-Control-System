#include "discord.h"

#include <cJSON.h>
#include <esp_crt_bundle.h>
#include <esp_rom_crc.h>
#include <esp_heap_caps.h>
#include <esp_http_client.h>
#include <esp_random.h>
#include <esp_websocket_client.h>
#include <freertos/FreeRTOS.h>
#include <freertos/queue.h>
#include <freertos/semphr.h>
#include <freertos/task.h>
#include <math.h>
#include <mbedtls/platform_util.h>
#include <nvs.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/time.h>
#include <time.h>

#include "board_time.h"
#include "commands.h"
#include "config.h"
#include "aictl.h"
#include "display.h"
#include "hwctl.h"
#include "log.h"
#include "monctl.h"
#include "net.h"
#include "presence.h"
#include "pushover.h"
#include "optos.h"
#include "pc_state.h"
#include "night.h"
#include "pcstats.h"
#include "power.h"
#include "screens.h"
#include "settings_or_example.h"
#include "sys.h"

#define API "https://discord.com/api/v10"
#define WS_BUF_SIZE (64 * 1024)

static esp_websocket_client_handle_t ws;
static volatile bool ready;
static volatile bool requestReconnect;
static uint32_t heartbeatMs, lastBeat;
static int32_t seq = -1;
static bool gotAck = true;

static char *wsBuf;
static int wsBufLen;
static bool wsMsgDropped;

// ---- hand-over to the main loop: one command at a time ----
static char reqLine[64];
static const size_t REQ_REPLY_MAX = 1500;
static char *reqReply;                      // REQ_REPLY_MAX bytes in PSRAM (discordInit)
static volatile uint32_t reqSeq, doneSeq;   // last request posted / last one the main loop finished
static SemaphoreHandle_t reqDone;           // wakes the waiter; doneSeq says whose command finished
static SemaphoreHandle_t restMutex[2];

// Waits until the main loop has finished request seq
static bool waitDone(uint32_t seq, uint32_t timeoutMs) {
  uint32_t t0 = nowMs();
  while (doneSeq != seq) {
    if (nowMs() - t0 >= timeoutMs) return false;
    xSemaphoreTake(reqDone, pdMS_TO_TICKS(50));
  }
  return true;
}

static bool runOnMainLoop(const char *line, uint32_t timeoutMs = 2500) {
  // a command that timed out may still be running on the main loop: reqLine
  // and reqReply stay its own until it finishes
  if (!waitDone(reqSeq, timeoutMs)) return false;
  snprintf(reqLine, sizeof reqLine, "%s", line);
  uint32_t seq = reqSeq + 1;
  reqSeq = seq;   // posted: discordPoll runs it (logCapture clears reqReply)
  return waitDone(seq, timeoutMs);
}

// PcHwCtl's GPU tuning stability guard (pc.tune_unstable): when it trips, the
// RX 6600 is back on stock until someone resets it from the PC GPU Tuning tab.
// Posted once per trip, to #pc-announcement and the phone. Whether this trip
// was posted is kept in NVS ("tune"/"alerted"): a bluescreen restarts the PC
// and the board with it, and PcHwCtl may trip at its own start.
static void tuneAlertedSave(int v) {
  nvs_handle_t h;
  if (nvs_open("tune", NVS_READWRITE, &h) != ESP_OK) return;
  nvs_set_u8(h, "alerted", (uint8_t)v);
  nvs_commit(h);
  nvs_close(h);
}

static void tuneWatch() {
  static int alerted = -1;   // -1 = not read from NVS yet
  if (alerted < 0) {
    uint8_t v = 0;
    nvs_handle_t h;
    if (nvs_open("tune", NVS_READONLY, &h) == ESP_OK) {
      nvs_get_u8(h, "alerted", &v);
      nvs_close(h);
    }
    alerted = v ? 1 : 0;
  }
  if (!pcStatsFresh()) return;
  float u = pcStat("pc.tune_unstable");
  if (isnan(u) || u < 0) return;   // -1: PcHwCtl down, unknown
  int now = u >= 1 ? 1 : 0;
  if (now == 0 && alerted) tuneAlertedSave(alerted = 0);
  if (now == 1 && !alerted) {
    tuneAlertedSave(alerted = 1);
    char why[64], desc[200];
    pcTextCopy("pc.tune_why", why, sizeof why);
    snprintf(desc, sizeof desc, "%s. The RX 6600 is back on stock clocks until the guard is reset (PC GPU Tuning tab).",
             why[0] && strcmp(why, "-") ? why : "The display driver crashed");
    discordPost(DC_PC, "GPU tuning tripped", desc, 0xED4245, 1);
    logMsg("tune: stability guard tripped (%s)", why);
  }
}

// A signed-out Claude CLI or Antigravity (agy) stops its card and breaks
// unattended agent runs: say so in #pc-announcement once it has held for a
// minute, then every hour until the helper reports a sign-in again. The
// Pushover copy goes at -1 (quiet) so the hourly repeat never rings.
static void signinWatch() {
  static const uint32_t HOLD_MS = 60000, REPEAT_MS = 3600000;
  struct Item { const char *title, *desc; uint32_t sinceMs, postedMs; bool out; };
  static Item items[2] = {
      {"Claude not logged in", "The Claude card and agent runs need it. Run: claude auth login", 0, 0, false},
      {"Antigravity not logged in", "agy has no sign-in, so its /usage read is paused. Sign in to agy (Google) on the PC.", 0, 0, false},
  };
  if (!pcStatsFresh()) return;
  const char *cErr = pcText("claude.err");
  bool out[2] = {!strcmp(cErr, "signed_out") || !strcmp(cErr, "not_logged_in") || !strcmp(cErr, "no_credentials"),
                 !strcmp(pcText("agy.err"), "signed_out")};
  uint32_t now = nowMs();
  for (int i = 0; i < 2; i++) {
    Item &it = items[i];
    if (!out[i]) {
      if (it.out && it.postedMs) logMsg("signin: %s cleared", it.title);
      it.out = false;
      it.postedMs = 0;
      continue;
    }
    if (!it.out) {
      it.out = true;
      it.sinceMs = now;
    }
    if (now - it.sinceMs < HOLD_MS) continue;
    if (it.postedMs && now - it.postedMs < REPEAT_MS) continue;
    it.postedMs = now ? now : 1;
    discordPost(DC_PC, it.title, it.desc, 0xFEE75C, -1);
    logMsg("signin: posted \"%s\"", it.title);
  }
}

void discordPoll() {
  tuneWatch();
  signinWatch();
  uint32_t seq = reqSeq;
  if (seq == doneSeq) return;
  logCapture(reqReply, REQ_REPLY_MAX);
  commandRun(reqLine);
  logCapture(nullptr, 0);
  doneSeq = seq;
  xSemaphoreGive(reqDone);
}

static void runAndGetFirstLine(const char *cmd, char *out, size_t outSize) {
  if (!runOnMainLoop(cmd)) {
    snprintf(out, outSize, "%s: no answer from the board", cmd);
    return;
  }
  if (!reqReply[0]) {
    snprintf(out, outSize, "(done)");
    return;
  }
  const char *nl = strchr(reqReply, '\n');
  size_t len = nl ? (size_t)(nl - reqReply) : strlen(reqReply);
  if (len >= outSize) len = outSize - 1;
  memcpy(out, reqReply, len);
  out[len] = 0;
  if (len > 0 && out[len - 1] == '\r') out[len - 1] = 0;
  if (!out[0]) snprintf(out, outSize, "(done)");
}

// ---- action notifications (FreeRTOS queue from main loop) ----
#define NOTIFY_QUEUE_DEPTH 8
#define NOTIFY_MSG_LEN 128

struct NotifyMsg {
  uint8_t ch;            // DiscordChannel
  bool plain;            // from discordNotify: title picked by the bot task
  int8_t prio;           // Pushover priority
  uint32_t color;
  char text[NOTIFY_MSG_LEN];
  char desc[480];         // the 2-hourly summary is up to 480 bytes
};

static QueueHandle_t notifyQueue;

void discordNotify(const char *what) {
  if (!DISCORD_TOKEN[0] || !notifyQueue || !what) return;
  NotifyMsg msg = {};
  msg.ch = DC_PC;
  msg.plain = true;
  snprintf(msg.text, sizeof msg.text, "%s", what);
  if (xQueueSend(notifyQueue, &msg, 0) != pdTRUE) logMsg("discord: queue full, dropped \"%.60s\"", msg.text);
}

void discordPost(DiscordChannel ch, const char *title, const char *desc, uint32_t color, int prio) {
  if (!title) return;
  // #weather-announcement and emergencies reach the phone from here, not from
  // the bot task: they ring while the gateway is down or reconnecting, and
  // with no token
  if (ch == DC_WEATHER || prio == 2) pushoverQueue(title, desc, prio);
  if (!DISCORD_TOKEN[0] || !notifyQueue) return;
  // on the heap, not the caller's stack (the weather task's is 9 KB)
  NotifyMsg *msg = (NotifyMsg *)heap_caps_calloc(1, sizeof(NotifyMsg), MALLOC_CAP_SPIRAM | MALLOC_CAP_8BIT);
  if (!msg) return;
  msg->ch = ch;
  msg->color = color;
  msg->prio = (int8_t)prio;
  snprintf(msg->text, sizeof msg->text, "%s", title);
  snprintf(msg->desc, sizeof msg->desc, "%s", desc ? desc : "");
  if (xQueueSend(notifyQueue, msg, 0) != pdTRUE) logMsg("discord: queue full, dropped \"%.60s\"", msg->text);
  heap_caps_free(msg);
}

static const char *channelId(DiscordChannel ch) {
  return ch == DC_WEATHER ? DISCORD_CH_WEATHER : DISCORD_CH_PC;
}

// ---- #logging: every log line, timestamped, posted in batches ----
#define LOG_RING_SIZE (8 * 1024)
#define LOG_POST_MAX 1900       // a message holds 2000 characters
static char *logRing;           // PSRAM
static size_t logLen;
static uint32_t logDropped;
static portMUX_TYPE logMux = portMUX_INITIALIZER_UNLOCKED;
static TaskHandle_t botTaskHandle;
static volatile bool postingLog;   // the bot task's own lines while posting the log are not logged

void discordLog(const char *line, size_t len) {
  if (!logRing || !len) return;
  if (postingLog && xTaskGetCurrentTaskHandle() == botTaskHandle) return;
  char ts[12] = "";
  struct tm t;
  if (boardLocalTime(&t)) snprintf(ts, sizeof ts, "%02d:%02d:%02d ", t.tm_hour, t.tm_min, t.tm_sec);
  if (len > 240) len = 240;
  size_t tl = strlen(ts);
  taskENTER_CRITICAL(&logMux);
  if (logLen + tl + len + 1 < LOG_RING_SIZE) {
    memcpy(logRing + logLen, ts, tl);
    memcpy(logRing + logLen + tl, line, len);
    logLen += tl + len;
    logRing[logLen++] = '\n';
  } else {
    logDropped++;
  }
  taskEXIT_CRITICAL(&logMux);
}

// ---- REST ----
struct HttpRespBuf {
  char *text;
  int cap;
  int len;
};

static esp_err_t httpEventHandler(esp_http_client_event_t *evt) {
  if (evt->event_id == HTTP_EVENT_ON_DATA) {
    HttpRespBuf *rb = (HttpRespBuf *)evt->user_data;
    if (rb && rb->text && rb->len < rb->cap - 1) {
      int copyLen = evt->data_len;
      if (rb->len + copyLen > rb->cap - 1) {
        copyLen = rb->cap - 1 - rb->len;   // rb->text is a pointer now: never sizeof it
      }
      memcpy(rb->text + rb->len, evt->data, copyLen);
      rb->len += copyLen;
      rb->text[rb->len] = '\0';
    }
  }
  return ESP_OK;
}

// out (optional) gets the response body
// Two connections: the bot task's (posts, log, panel) and everyone else's
// (button presses, which Discord wants answered within 3 s)
static int rest(const char *method, const char *path, const char *body, char *out = nullptr, size_t outCap = 0) {
  int slot = xTaskGetCurrentTaskHandle() == botTaskHandle ? 0 : 1;
  SemaphoreHandle_t mtx = restMutex[slot];
  if (mtx) xSemaphoreTake(mtx, portMAX_DELAY);
  static esp_http_client_handle_t clients[2];
  static HttpRespBuf respBufs[2];
  static char respFallback[2][128];
  esp_http_client_handle_t &client = clients[slot];
  HttpRespBuf &respBuf = respBufs[slot];
  if (!respBuf.text) {
    respBuf.text = (char *)heap_caps_malloc(8192, MALLOC_CAP_SPIRAM);
    respBuf.cap = respBuf.text ? 8192 : sizeof respFallback[slot];
    if (!respBuf.text) respBuf.text = respFallback[slot];
  }
  char url[720];
  snprintf(url, sizeof url, "%s%s", API, path);

  respBuf.len = 0;
  respBuf.text[0] = 0;
  if (out && outCap) out[0] = 0;

  if (!client) {
    esp_http_client_config_t cfg = {};
    cfg.url = url;
    cfg.crt_bundle_attach = esp_crt_bundle_attach;
    cfg.keep_alive_enable = true;
    cfg.keep_alive_idle = 5;
    cfg.keep_alive_interval = 5;
    cfg.keep_alive_count = 3;
    cfg.event_handler = httpEventHandler;
    cfg.user_data = &respBuf;
    cfg.timeout_ms = 10000;
    cfg.buffer_size = 2048;      // Discord's response headers
    cfg.buffer_size_tx = 1536;   // request line with an interaction token, plus headers
    client = esp_http_client_init(&cfg);
    if (!client) {
      if (mtx) xSemaphoreGive(mtx);
      return -1;
    }
  } else {
    esp_http_client_set_url(client, url);
  }

  esp_http_client_method_t m = HTTP_METHOD_GET;
  if (!strcmp(method, "POST")) m = HTTP_METHOD_POST;
  else if (!strcmp(method, "PUT")) m = HTTP_METHOD_PUT;
  else if (!strcmp(method, "DELETE")) m = HTTP_METHOD_DELETE;
  else if (!strcmp(method, "PATCH")) m = HTTP_METHOD_PATCH;
  esp_http_client_set_method(client, m);

  char auth[128];
  snprintf(auth, sizeof auth, "Bot %s", DISCORD_TOKEN);
  esp_http_client_set_header(client, "Authorization", auth);
  mbedtls_platform_zeroize(auth, sizeof auth);   // the client keeps its own copy: none left on this stack for a core dump
  esp_http_client_set_header(client, "Content-Type", "application/json");
  esp_http_client_set_header(client, "User-Agent", "DiscordBot (https://github.com/lnminh1411/ESP32-PC-Control-System, 1.0)");

  if (body && body[0]) {
    esp_http_client_set_post_field(client, body, strlen(body));
  } else {
    esp_http_client_set_post_field(client, nullptr, 0);
  }

  // Discord drops idle keep-alive connections after a few minutes; writing to
  // one fails with "connection reset" (3 error lines in #logging) before the
  // retry below. Start fresh when the last request is older than 60 s.
  static uint32_t lastUseMs[2];
  if (lastUseMs[slot] && nowMs() - lastUseMs[slot] > 60000) esp_http_client_close(client);
  esp_err_t err = esp_http_client_perform(client);
  lastUseMs[slot] = nowMs();
  if (err != ESP_OK) {
    esp_http_client_close(client);
    respBuf.len = 0;
    respBuf.text[0] = 0;
    err = esp_http_client_perform(client);
  }

  int code = esp_http_client_get_status_code(client);
  // Discord's proxy (envoy) failing before the API ("envoy overloaded",
  // "upstream connect error ... before headers"): a 5xx in plain text, not
  // JSON, so the request never reached Discord and one more try is safe,
  // on a fresh connection (likely another edge host). Button acks lost to it
  // showed "This interaction failed" though the click had worked.
  if (err == ESP_OK && code >= 502 && code <= 504 && respBuf.text[0] != '{') {
    char first[96];
    snprintf(first, sizeof first, "%d %.80s", code, respBuf.text);
    esp_http_client_close(client);
    respBuf.len = 0;
    respBuf.text[0] = 0;
    err = esp_http_client_perform(client);
    lastUseMs[slot] = nowMs();
    code = err == ESP_OK ? esp_http_client_get_status_code(client) : 0;
    logMsg("discord: %s got %s from Discord's proxy, tried again: %d", method, first, code);
  }
  // the path without interaction tokens (long, and not for #logging)
  char shown[64];
  strlcpy(shown, path, sizeof shown);   // cut short on purpose
  if (!strncmp(path, "/interactions/", 14) || !strncmp(path, "/webhooks/", 10)) {
    char *tok = strchr(shown + 1, '/');
    tok = tok ? strchr(tok + 1, '/') : nullptr;
    if (tok) snprintf(tok, shown + sizeof shown - tok, "/...");
  }
  if (err != ESP_OK) {
    logMsg("discord: %s %s -> err %s", method, shown, esp_err_to_name(err));
    if (mtx) xSemaphoreGive(mtx);
    return -1;
  }
  if (code < 200 || code >= 300) {
    logMsg("discord: %s %s -> %d %.160s", method, shown, code, respBuf.text);
  }
  if (respBuf.len >= respBuf.cap - 1) logMsg("discord: %s %s response cut at %d bytes", method, shown, respBuf.len);
  if (out && outCap) snprintf(out, outCap, "%s", respBuf.text);
  if (mtx) xSemaphoreGive(mtx);
  return code;
}

// cJSON_AddItemToArray leaves item with the caller when arr is NULL (an
// earlier allocation failed): free it there instead of leaking it
static void addItem(cJSON *arr, cJSON *item) {
  if (!cJSON_AddItemToArray(arr, item)) cJSON_Delete(item);
}

static void postChannelEmbed(DiscordChannel ch, const char *title, const char *desc, uint32_t color, int prio = 0) {
  // #pc-announcement goes to the phone too (#weather-announcement and emergencies already did, in discordPost)
  if (ch == DC_PC && prio != 2) pushoverQueue(title, desc, prio);
  const char *chId = channelId(ch);
  if (!chId[0]) return;
  cJSON *root = cJSON_CreateObject();
  cJSON *embeds = cJSON_AddArrayToObject(root, "embeds");
  cJSON *embed = cJSON_CreateObject();
  cJSON_AddStringToObject(embed, "title", title);
  if (desc && desc[0]) cJSON_AddStringToObject(embed, "description", desc);
  cJSON_AddNumberToObject(embed, "color", color);
  addItem(embeds, embed);
  char *body = cJSON_PrintUnformatted(root);
  cJSON_Delete(root);

  char path[128];
  snprintf(path, sizeof path, "/channels/%s/messages", chId);
  rest("POST", path, body);
  free(body);
}

// One batch of the log ring as a code block in #logging
static void postLogBatch() {
  static char *chunk;   // PSRAM: internal RAM is kept for TLS and task stacks
  if (!chunk) chunk = (char *)heap_caps_malloc(LOG_POST_MAX + 64, MALLOC_CAP_SPIRAM);
  if (!chunk) return;
  size_t n = 0;
  uint32_t dropped;
  taskENTER_CRITICAL(&logMux);
  n = logLen < LOG_POST_MAX ? logLen : LOG_POST_MAX;
  if (n < logLen) {   // whole lines only
    while (n > 0 && logRing[n - 1] != '\n') n--;
    if (!n) n = LOG_POST_MAX;
  }
  memcpy(chunk, logRing, n);
  memmove(logRing, logRing + n, logLen - n);
  logLen -= n;
  dropped = logDropped;
  logDropped = 0;
  taskEXIT_CRITICAL(&logMux);
  if (!n) return;
  while (n && chunk[n - 1] == '\n') n--;
  chunk[n] = 0;
  for (size_t i = 0; i < n; i++)
    if (chunk[i] == '`') chunk[i] = '\'';   // keep the code block closed

  char *content = (char *)malloc(n + 64);
  if (!content) return;
  memcpy(content, "```\n", 4);
  memcpy(content + 4, chunk, n);
  strcpy(content + 4 + n, dropped ? "\n```(some lines dropped)" : "\n```");
  cJSON *root = cJSON_CreateObject();
  cJSON_AddStringToObject(root, "content", content);
  cJSON *am = cJSON_AddObjectToObject(root, "allowed_mentions");
  cJSON_AddArrayToObject(am, "parse");
  char *body = cJSON_PrintUnformatted(root);
  cJSON_Delete(root);
  free(content);

  char path[128];
  snprintf(path, sizeof path, "/channels/%s/messages", DISCORD_CH_LOG);
  postingLog = true;
  rest("POST", path, body);
  postingLog = false;
  free(body);
}

// ---- actions panel tracking ----
static char panelToken[256];   // interaction tokens run past 128 characters
static uint32_t panelTouchedMs, panelOpenedMs;
#define PANEL_TOKEN_LIFE_MS (14 * 60 * 1000UL)   // interaction tokens die at 15 min
static bool panelActive;
static char lastPanelResult[128];

static void deleteActivePanel() {
  if (!panelActive || !panelToken[0] || !DISCORD_APP_ID[0]) return;
  char delPath[640];
  snprintf(delPath, sizeof delPath, "/webhooks/%s/%s/messages/@original", DISCORD_APP_ID, panelToken);
  rest("DELETE", delPath, "");
  panelActive = false;
  panelToken[0] = 0;
}

// ---- #control: the standing panel message ----
static char ctlMsgId[24];   // its message id, kept in NVS with the channel it is in

// ---- slash command registration ----
static void registerCommands() {
  cJSON *root = cJSON_CreateArray();
  cJSON *c = cJSON_CreateObject();
  cJSON_AddStringToObject(c, "name", "actions");
  cJSON_AddStringToObject(c, "description", "Open the ESP32 PC Control panel (only you see it)");
  addItem(root, c);
  char *body = cJSON_PrintUnformatted(root);
  cJSON_Delete(root);

  char path[128];
  snprintf(path, sizeof path, "/applications/%s/guilds/%s/commands", DISCORD_APP_ID, DISCORD_GUILD_ID);
  int code = rest("PUT", path, body);
  free(body);
  if (code >= 200 && code < 300) logMsg("discord: slash commands registered");
}

// ---- UI builders ----
enum PanelView {
  PANEL_NORMAL,
  PANEL_CONFIRM_RESET,
  PANEL_CONFIRM_SLEEP,
  PANEL_CONFIRM_RESTART,
  PANEL_CONFIRM_SHUTDOWN,
  PANEL_CONFIRM_HIBERNATE,
  PANEL_CONFIRM_REBOOT,
  PANEL_CONFIRM_AI_FORCE,
  PANEL_CONFIRM_AI_RELOAD,
  PANEL_CONFIRM_AI_GATEWAY
};

// Panel tabs; the #control panel and the /actions panel each remember theirs
enum PanelCat : uint8_t { CAT_DOOR, CAT_PC, CAT_RGB, CAT_FAN, CAT_GPU, CAT_MON, CAT_AI, CAT_BOARD, CAT_DISPLAY, CAT_COUNT };
static const char *const CAT_LABEL[CAT_COUNT] = {"Door", "PC Control", "PC Case RGB LEDs", "PC Fan Control", "PC GPU Tuning",
                                                 "PC Monitor Control", "Local Agent Control", "ESP32 Board Control",
                                                 "ESP32 Display Control"};
static const char *const CAT_ID[CAT_COUNT] = {"tab_door", "tab_pc", "tab_rgb", "tab_fan", "tab_gpu", "tab_mon", "tab_ai",
                                              "tab_board", "tab_display"};
static uint8_t catStanding = CAT_PC, catEphemeral = CAT_PC;
static void addTuneSelect(cJSON *comps);   // PC GPU Tuning tab, with its handler further down
static uint8_t &panelCat(bool standing) { return standing ? catStanding : catEphemeral; }

// Faces the Display tab offers per panel, as the `face` command names them
struct FaceOpt { const char *name, *label; Face f; };
static const FaceOpt FACE_OPTS[] = {
  {"auto", "Auto (follows the PC)", FACE_NONE}, {"pc", "PC stats", FACE_PC_STATS}, {"gif", "GIF", FACE_GIF},
  {"media", "Media", FACE_MEDIA}, {"weather", "Weather", FACE_WEATHER}, {"ai", "AI usage", FACE_AI_USAGE},
  {"localai", "Local AI", FACE_LOCAL_AI}, {"clock", "Clock", FACE_CLOCK}};

static const char *faceLabel(Face f) {
  for (const FaceOpt &o : FACE_OPTS)
    if (o.f == f) return o.label;
  return "other";
}

static void addButton(cJSON *row, const char *label, const char *id, int style) {
  cJSON *b = cJSON_CreateObject();
  cJSON_AddNumberToObject(b, "type", 2);
  cJSON_AddStringToObject(b, "label", label);
  cJSON_AddStringToObject(b, "custom_id", id);
  cJSON_AddNumberToObject(b, "style", style); // 1 blurple, 2 grey, 3 green, 4 red
  addItem(row, b);
}

static cJSON *addRow(cJSON *comps) {
  cJSON *r = cJSON_CreateObject();
  cJSON_AddNumberToObject(r, "type", 1);
  cJSON *rowComps = cJSON_AddArrayToObject(r, "components");
  if (!cJSON_AddItemToArray(comps, r)) {
    cJSON_Delete(r);   // rowComps went with it
    return nullptr;
  }
  return rowComps;
}

// Panel buttons: Discord sizes a button by its label, so every label gets
// padded to the widest one on the panel and rows hold three. A row then fits
// a phone, and one that still wraps keeps its columns. The padding is U+2800
// (braille blank): Discord trims spaces, not that.
struct Btn { char label[32]; char id[20]; int style; };
struct BtnList {
  Btn b[15];
  int n = 0;
  void add(const char *label, const char *id, int style) {
    if (n >= (int)(sizeof b / sizeof b[0])) return;
    snprintf(b[n].label, sizeof b[n].label, "%s", label);
    snprintf(b[n].id, sizeof b[n].id, "%s", id);
    b[n++].style = style;
  }
};
static const int BTN_PER_ROW = 3;
static const int BTN_PAD_PER_10 = 10;    // blanks per 10 characters a label is short of the widest

static int labelChars(const char *s) {   // UTF-8 code points
  int n = 0;
  for (; *s; s++) n += ((uint8_t)*s & 0xC0) != 0x80;
  return n;
}

static void addButtonGrid(cJSON *comps, const BtnList &l, int perRow = BTN_PER_ROW) {
  int widest = 0;
  for (int i = 0; i < l.n; i++) {
    int c = labelChars(l.b[i].label);
    if (c > widest) widest = c;
  }
  cJSON *r = nullptr;
  for (int i = 0; i < l.n; i++) {
    if (i % perRow == 0 && !(r = addRow(comps))) return;
    int pad = ((widest - labelChars(l.b[i].label)) * BTN_PAD_PER_10 + 5) / 10;
    char label[160];
    size_t len = 0;
    for (int k = 0; k < pad / 2 && len + 3 < sizeof label; k++) { memcpy(label + len, "\xE2\xA0\x80", 3); len += 3; }
    len += snprintf(label + len, sizeof label - len, "%s", l.b[i].label);
    for (int k = 0; k < pad - pad / 2 && len + 3 < sizeof label; k++) { memcpy(label + len, "\xE2\xA0\x80", 3); len += 3; }
    label[len < sizeof label ? len : sizeof label - 1] = 0;
    addButton(r, label, l.b[i].id, l.b[i].style);
  }
}

// Screen picker for one panel: a select menu with the override marked
static void addFaceSelect(cJSON *comps, int panel) {
  cJSON *row = addRow(comps);
  cJSON *sel = cJSON_CreateObject();
  cJSON_AddNumberToObject(sel, "type", 3);
  char id[12];
  snprintf(id, sizeof id, "face_%d", panel + 1);
  cJSON_AddStringToObject(sel, "custom_id", id);
  cJSON *opts = cJSON_AddArrayToObject(sel, "options");
  for (const FaceOpt &o : FACE_OPTS) {
    cJSON *op = cJSON_CreateObject();
    char label[48];
    snprintf(label, sizeof label, "Panel %d: %s", panel + 1, o.label);
    cJSON_AddStringToObject(op, "label", label);
    cJSON_AddStringToObject(op, "value", o.name);
    if (screensForce[panel] == o.f) cJSON_AddBoolToObject(op, "default", true);
    addItem(opts, op);
  }
  addItem(row, sel);
}

// Status LED brightness in 10 % steps (saved); night mode caps it at 20 %
static void addLedSelect(cJSON *comps) {
  cJSON *sel = cJSON_CreateObject();
  cJSON_AddNumberToObject(sel, "type", 3);
  cJSON_AddStringToObject(sel, "custom_id", "led_bright");
  char ph[40];
  snprintf(ph, sizeof ph, "Status LED max: %u %%", (unsigned)ledBrightness());
  cJSON_AddStringToObject(sel, "placeholder", ph);
  cJSON *opts = cJSON_AddArrayToObject(sel, "options");
  for (int v = 10; v <= 100; v += 10) {
    cJSON *op = cJSON_CreateObject();
    char label[32], val[8];
    snprintf(label, sizeof label, "Status LED max %d %%", v);
    snprintf(val, sizeof val, "%d", v);
    cJSON_AddStringToObject(op, "label", label);
    cJSON_AddStringToObject(op, "value", val);
    if (v == ledBrightness()) cJSON_AddBoolToObject(op, "default", true);
    addItem(opts, op);
  }
  addItem(addRow(comps), sel);
}

// Brightness for every panel in 5 % steps (saved, as `bl all` does), plus Off
static void addBrightnessSelect(cJSON *comps) {
  cJSON *sel = cJSON_CreateObject();
  cJSON_AddNumberToObject(sel, "type", 3);
  cJSON_AddStringToObject(sel, "custom_id", "bright");
  bool same = true;
  for (int i = 1; i < N_PANELS; i++) same = same && backlightPct(i) == backlightPct(0);
  int cur = backlightForcedOff() ? 0 : same ? backlightPct(0) : -1;
  char ph[40];
  if (cur < 0) snprintf(ph, sizeof ph, "Brightness: mixed");
  else snprintf(ph, sizeof ph, "Brightness: %d %%", cur);
  cJSON_AddStringToObject(sel, "placeholder", ph);
  cJSON *opts = cJSON_AddArrayToObject(sel, "options");
  for (int v = 0; v <= 100; v += 5) {
    cJSON *op = cJSON_CreateObject();
    char label[24], val[8];
    if (v) snprintf(label, sizeof label, "Brightness %d %%", v);
    else snprintf(label, sizeof label, "Displays off");
    snprintf(val, sizeof val, "%d", v);
    cJSON_AddStringToObject(op, "label", label);
    cJSON_AddStringToObject(op, "value", val);
    if (v == cur) cJSON_AddBoolToObject(op, "default", true);
    addItem(opts, op);
  }
  addItem(addRow(comps), sel);
}

// RGB tab (PcHwCtl via the PC, hwctl.h). Commands go to one group, PcHwCtl's
// names: all, main (motherboard + ARGB headers) or ram. A pick here holds
// until "Auto" hands the group back to PcHwCtl's own rules.
struct RgbOpt { const char *value, *label; };
static const RgbOpt RGB_GROUPS[] = {HW_RGB_GROUPS};
static const RgbOpt RGB_MODES[] = {
  {"auto", "Auto (PcHwCtl rules)"}, {"off", "Off"}, {"static", "Static color"},
  {"breathing", "Breathing"}, {"rainbow", "Rainbow"}, {"gradient", "Gradient"}};
static const RgbOpt RGB_COLORS[] = {
  {"#ff0000", "Red"}, {"#ff6000", "Orange"}, {"#ffd000", "Yellow"}, {"#00ff00", "Green"},
  {"#00ffd0", "Cyan"}, {"#0040ff", "Blue"}, {"#8000ff", "Purple"}, {"#ff00a0", "Pink"},
  {"#ffffff", "White"}, {"#ffb070", "Warm white"}};
static const RgbOpt RGB_BRIGHT[] = {{"0", "LEDs dark (0 %)"}, {"10", "Brightness 10 %"}, {"20", "Brightness 20 %"},
  {"30", "Brightness 30 %"}, {"40", "Brightness 40 %"}, {"50", "Brightness 50 %"}, {"60", "Brightness 60 %"},
  {"70", "Brightness 70 %"}, {"80", "Brightness 80 %"}, {"90", "Brightness 90 %"}, {"100", "Brightness 100 %"}};
#define RGB_N(a) ((int)(sizeof(a) / sizeof((a)[0])))
static uint8_t rgbGroup = 0;             // index into RGB_GROUPS
static char rgbColor[8] = "#ffffff";     // last color picked here
static bool rgbBreathing = false;        // a color pick keeps breathing going

static const char *rgbColorLabel(const char *hex) {
  for (const RgbOpt &o : RGB_COLORS)
    if (!strcmp(o.value, hex)) return o.label;
  return hex;
}

static void addRgbSelect(cJSON *comps, const char *id, const char *placeholder, const RgbOpt *opts, int n) {
  cJSON *sel = cJSON_CreateObject();
  cJSON_AddNumberToObject(sel, "type", 3);
  cJSON_AddStringToObject(sel, "custom_id", id);
  cJSON_AddStringToObject(sel, "placeholder", placeholder);
  cJSON *arr = cJSON_AddArrayToObject(sel, "options");
  for (int i = 0; i < n; i++) {
    cJSON *op = cJSON_CreateObject();
    cJSON_AddStringToObject(op, "label", opts[i].label);
    cJSON_AddStringToObject(op, "value", opts[i].value);
    addItem(arr, op);
  }
  addItem(addRow(comps), sel);
}

// Mode, color and brightness pickers; no option marked, so picking the same
// one again re-sends it
static void addRgbRows(cJSON *comps) {
  const char *g = RGB_GROUPS[rgbGroup].label;
  char ph[64];
  snprintf(ph, sizeof ph, "Mode for %s", g);
  addRgbSelect(comps, "rgb_mode", ph, RGB_MODES, RGB_N(RGB_MODES));
  snprintf(ph, sizeof ph, "Color for %s (last: %s)", g, rgbColorLabel(rgbColor));
  addRgbSelect(comps, "rgb_color", ph, RGB_COLORS, RGB_N(RGB_COLORS));
  float b = pcStat("hw.rgb.bright");   // one setting for every group in PcHwCtl
  if (isnan(b)) snprintf(ph, sizeof ph, "Brightness (all groups)");
  else snprintf(ph, sizeof ph, "Brightness: %d %% (all groups)", (int)lroundf(b));
  addRgbSelect(comps, "rgb_bright", ph, RGB_BRIGHT, RGB_N(RGB_BRIGHT));
}

// One rgb command from a panel pick; the footer gets PcHwCtl's answer
static bool rgbCommand(const char *cmd, const char *what) {
  char reply[96];
  bool ok = hwRun(cmd, 3000, reply, sizeof reply);
  if (ok) snprintf(lastPanelResult, sizeof lastPanelResult, "%s", what);
  else snprintf(lastPanelResult, sizeof lastPanelResult, "%.56s failed: %.56s", what, !strncmp(reply, "err ", 4) ? reply + 4 : reply);
  logMsg("discord: %s -> %s", cmd, reply);
  // what changed on the PC goes to the PC channel too
  if (ok) {
    bool fan = !strncmp(cmd, "fan ", 4);
    discordPost(DC_PC, fan ? "PC Fan Control" : "PC Case RGB LEDs", what, fan ? 0x1ABC9C : 0x9B59B6);
  }
  return ok;
}

// Local Agent Control tab (LocalAIHost via the PC, aictl.h). The service's
// status, squeezed by the PC into "model=asleep ctx=- want=128k idle=20
// keep=on busy=0 down=none last=-", is fetched when the tab opens, on Refresh
// and after each action; live model state comes from the hub's ai.* keys.
static char aiStatus[121] = "";          // last status words, "" = unknown
static char aiStatusErr[64] = "";        // why the last status failed
static int aiIdleOn = LOCAL_AI_IDLE_MIN; // auto-unload minutes to restore after "off"

static void aiRefreshStatus() {
  char out[121];
  if (aiRun("status", 8000, out, sizeof out)) {
    snprintf(aiStatus, sizeof aiStatus, "%s", out[2] == ' ' ? out + 3 : "");
    aiStatusErr[0] = 0;
  } else {
    aiStatus[0] = 0;
    snprintf(aiStatusErr, sizeof aiStatusErr, "%.60s", !strncmp(out, "err ", 4) ? out + 4 : out);
  }
}

// One word of aiStatus ("idle" -> "20"); "" when missing
static const char *aiField(const char *key, char *buf, size_t size) {
  buf[0] = 0;
  size_t kl = strlen(key);
  for (const char *p = aiStatus; *p;) {
    while (*p == ' ') p++;
    const char *e = strchr(p, ' ');
    size_t wl = e ? (size_t)(e - p) : strlen(p);
    if (wl > kl && !strncmp(p, key, kl) && p[kl] == '=') {
      size_t vl = wl - kl - 1;
      if (vl >= size) vl = size - 1;
      memcpy(buf, p + kl + 1, vl);
      buf[vl] = 0;
      return buf;
    }
    p += wl;
  }
  return buf;
}

// 12 buttons, 4 rows. Context is one button that switches to the other size.
// Labels stay at 10 characters or less: addButtonGrid pads every label to the
// widest, and a 13-14 character one ("Wake gateway ?") cut the row off on a
// phone (2026-12-19).
static void addAiButtons(BtnList &l) {
  char idle[8], keep[8], want[8];
  aiField("idle", idle, sizeof idle);
  aiField("keep", keep, sizeof keep);
  aiField("want", want, sizeof want);
  if (atoi(idle) > 0) aiIdleOn = atoi(idle);

  l.add("Load", "ai_load", 3);
  l.add("Unload", "ai_unload", 2);
  l.add("Reload", "ai_reload", 4);
  l.add("Force off", "ai_force", 4);
  l.add("Warm cache", "ai_warm", 2);
  l.add("Guard test", "ai_guard", 2);

  bool heavy = !strcmp(want, "256k"), normal = !strcmp(want, "128k");   // unknown: a press asks for 128K
  l.add(heavy ? "Ctx 256K" : normal ? "Ctx 128K" : "Ctx ?", normal ? "ai_ctx_heavy" : "ai_ctx_default", 1);
  char label[32];   // auto-unload after this many idle minutes
  if (!idle[0] || !strcmp(idle, "-")) snprintf(label, sizeof label, "Unload ?");
  else if (atoi(idle) == 0) snprintf(label, sizeof label, "Unload off");
  else snprintf(label, sizeof label, "Unload %.3sm", idle);
  l.add(label, "ai_idle", 2);
  bool awake = !strcmp(keep, "on");
  l.add(awake ? "\xE2\x9C\x93 Awake" : keep[0] && strcmp(keep, "-") ? "Keep awake" : "Awake ?", "ai_keep", awake ? 1 : 2);

  // The OpenClaw gateway runs on demand (LocalAIHost GATEWAY_ON_DEMAND): asleep
  // is its normal idle state, a bot message or Wake starts it (~2 min).
  char gw[12];
  aiField("gw", gw, sizeof gw);
  if (!strcmp(gw, "awake")) l.add("Sleep GW", "ai_gw_sleep", 2);
  else l.add(gw[0] && strcmp(gw, "-") ? "Wake GW" : "Wake GW ?", "ai_gw_wake", 3);
  l.add("Web UI \xE2\x86\xBB", "ai_webui", 2);
  l.add("Proxy \xE2\x86\xBB", "ai_proxy", 2);
}

// Fan tab (PcHwCtl via the PC, same relay as RGB). A speed pick is an
// override for the chosen hold time (PcHwCtl needs a ttl for fans, max 1 h);
// each fan's floorPct still wins (CPU 50 %, pump 100 %). Auto drops the
// override and any curve switch. Fan keys and curve names are PcHwCtl's
// config (C:\ProgramData\PcHwCtl\pchwctl.json). "All fans" is PcHwCtl's
// `all`, the GPUs included; "Case fans" is the three case fan keys, one
// command each. The GPU fans run their own curves (RX 6600 through the
// driver's OD8 fan curve, RTX 3050 through LHM) and get a Zero RPM menu in
// place of the curve menu.
static const RgbOpt FAN_TARGETS[] = {HW_FAN_TARGETS};
static const char *const FAN_CASE_KEYS[] = {HW_FAN_CASE_KEYS};
static const RgbOpt FAN_SHOWN[] = {HW_FAN_SHOWN};   // embed rows: state.txt keys use _ for -
static const RgbOpt FAN_ZERO_RPM[] = {{"on", "Zero RPM: on (stops when cool)"}, {"off", "Zero RPM: off (always spins)"},
  {"default", "Zero RPM: config default"}};
static const RgbOpt FAN_SPEEDS[] = {{"20", "Speed 20 %"}, {"30", "Speed 30 %"}, {"40", "Speed 40 %"}, {"50", "Speed 50 %"},
  {"60", "Speed 60 %"}, {"70", "Speed 70 %"}, {"80", "Speed 80 %"}, {"90", "Speed 90 %"}, {"100", "Speed 100 %"}};
static const RgbOpt FAN_CURVES[] = {{"graph", "Curve: graph"}, {"flat", "Curve: flat"}, {"auto", "Curve: auto"}};
static const int FAN_HOLD_MIN[] = {HW_FAN_HOLD_MIN};
static uint8_t fanTarget = 0;            // index into FAN_TARGETS
static uint8_t fanHold = 1;              // index into FAN_HOLD_MIN

static void addFanRows(cJSON *comps) {
  cJSON *sel = cJSON_CreateObject();
  cJSON_AddNumberToObject(sel, "type", 3);
  cJSON_AddStringToObject(sel, "custom_id", "fan_target");
  cJSON *arr = cJSON_AddArrayToObject(sel, "options");
  for (int i = 0; i < RGB_N(FAN_TARGETS); i++) {
    cJSON *op = cJSON_CreateObject();
    char label[40];
    snprintf(label, sizeof label, "Target: %s", FAN_TARGETS[i].label);
    cJSON_AddStringToObject(op, "label", label);
    cJSON_AddStringToObject(op, "value", FAN_TARGETS[i].value);
    if (i == fanTarget) cJSON_AddBoolToObject(op, "default", true);
    addItem(arr, op);
  }
  addItem(addRow(comps), sel);

  char ph[64];
  snprintf(ph, sizeof ph, "Speed for %s (hold %d min)", FAN_TARGETS[fanTarget].label, FAN_HOLD_MIN[fanHold]);
  addRgbSelect(comps, "fan_pct", ph, FAN_SPEEDS, RGB_N(FAN_SPEEDS));
  const char *t = FAN_TARGETS[fanTarget].value;
  if (!strncmp(t, "gpu-", 4)) {
    snprintf(ph, sizeof ph, "Zero RPM for %s", FAN_TARGETS[fanTarget].label);
    addRgbSelect(comps, "fan_zr", ph, FAN_ZERO_RPM, RGB_N(FAN_ZERO_RPM));
  } else {
    snprintf(ph, sizeof ph, "Curve for %s", FAN_TARGETS[fanTarget].label);
    addRgbSelect(comps, "fan_curve", ph, FAN_CURVES, RGB_N(FAN_CURVES));
  }
}

// PC Monitor Control tab (DDC/CI through the PC's user-session half,
// monctl.h). The monitors and their state come from the mon.* stats,
// numbered from the left; picks go to one monitor or to all of them.
static const RgbOpt MON_BRIGHT[] = {{"0", "Brightness 0 %"}, {"10", "Brightness 10 %"}, {"20", "Brightness 20 %"},
  {"30", "Brightness 30 %"}, {"40", "Brightness 40 %"}, {"50", "Brightness 50 %"}, {"60", "Brightness 60 %"},
  {"70", "Brightness 70 %"}, {"80", "Brightness 80 %"}, {"90", "Brightness 90 %"}, {"100", "Brightness 100 %"}};
static uint8_t monTarget = 0;            // 0 = all monitors, else the monitor's number

static int monCount() {
  float n = pcStat("mon.count");
  if (isnan(n) || n < 0) return 0;
  return n > 24 ? 24 : (int)n;           // a select menu holds 25 options, one is "All"
}

// "2 MSI PRO MP275 (main)"
static void monLabel(int n, char *buf, size_t size) {
  char k[24];
  snprintf(k, sizeof k, "mon.%d.name", n);
  char name[48];   // the bot task: a copy, the main loop rewrites the table
  pcTextCopy(k, name, sizeof name);
  snprintf(k, sizeof k, "mon.%d.main", n);
  snprintf(buf, size, "%d %.40s%s", n, *name ? name : "Monitor", pcStat(k) >= 1 ? " (main)" : "");
}

static void monTargetLabel(char *buf, size_t size) {
  if (!monTarget || monTarget > monCount()) snprintf(buf, size, "All monitors");
  else monLabel(monTarget, buf, size);
}

static void addMonRows(cJSON *comps) {
  int n = monCount();
  if (monTarget > n) monTarget = 0;
  cJSON *sel = cJSON_CreateObject();
  cJSON_AddNumberToObject(sel, "type", 3);
  cJSON_AddStringToObject(sel, "custom_id", "mon_target");
  cJSON *arr = cJSON_AddArrayToObject(sel, "options");
  for (int i = 0; i <= n; i++) {
    cJSON *op = cJSON_CreateObject();
    char name[64], label[80], value[12];
    if (i) monLabel(i, name, sizeof name);
    else snprintf(name, sizeof name, "All monitors");
    snprintf(label, sizeof label, "Target: %s", name);
    if (i) snprintf(value, sizeof value, "%d", i);
    else snprintf(value, sizeof value, "all");
    cJSON_AddStringToObject(op, "label", label);
    cJSON_AddStringToObject(op, "value", value);
    if (i == monTarget) cJSON_AddBoolToObject(op, "default", true);
    addItem(arr, op);
  }
  addItem(addRow(comps), sel);

  char t[64], ph[88];
  monTargetLabel(t, sizeof t);
  snprintf(ph, sizeof ph, "Brightness for %s", t);
  addRgbSelect(comps, "mon_bright", ph, MON_BRIGHT, RGB_N(MON_BRIGHT));
}

// mon.<n>.power: 1 on, 0 off, -1 or missing unknown
static int monPower(int n) {
  char k[24];
  snprintf(k, sizeof k, "mon.%d.power", n);
  float p = pcStat(k);
  return isnan(p) || p < 0 ? -1 : p >= 1 ? 1 : 0;
}

// Power buttons, two rows: one per monitor ("Mon 2: on", a press switches
// it) and All on / All off. With more than 4 monitors there is no room, so
// the on / off pair works on the target picked above instead.
static void addMonButtons(BtnList &l) {
  int n = monCount();
  if (n + 2 <= 2 * BTN_PER_ROW) {
    for (int i = 1; i <= n; i++) {
      int p = monPower(i);
      char label[24], id[16];
      snprintf(label, sizeof label, "Mon %d: %s", i, p > 0 ? "on" : p == 0 ? "off" : "?");
      snprintf(id, sizeof id, "mon_pw_%d", i);
      l.add(label, id, p > 0 ? 3 : 2);
    }
    l.add("All on", "mon_on", 3);
    l.add("All off", "mon_off", 4);
  } else {
    l.add("Target on", "mon_ton", 3);
    l.add("Target off", "mon_toff", 4);
  }
}

static void addField(cJSON *fields, const char *name, const char *value) {
  cJSON *f = cJSON_CreateObject();
  cJSON_AddStringToObject(f, "name", name);
  cJSON_AddStringToObject(f, "value", value);
  cJSON_AddBoolToObject(f, "inline", true);
  addItem(fields, f);
}

// "--" for a stat the PC has not sent
static const char *orDash(double v, char *buf, size_t cap, const char *fmt, double scale = 1.0) {
  if (isnan(v)) return "--";
  snprintf(buf, cap, fmt, v * scale);
  return buf;
}

// Network rate in bytes/s: "850 KB/s", "1.2 MB/s"
static void fmtRate(double b, char *buf, size_t cap) {
  if (isnan(b)) { snprintf(buf, cap, "--"); return; }
  bool mb = b >= 1048576.0;
  double v = mb ? b / 1048576.0 : b / 1024.0;
  snprintf(buf, cap, v >= 100.0 ? "%.0f %s" : "%.1f %s", v, mb ? "MB/s" : "KB/s");
}

// The PC's components, from the stats service: what the PC stats face shows
static void addPcStatsFields(cJSON *fields) {
  if (!pcStatsFresh()) {
    addField(fields, "Components", pcState() == PC_ON ? "no data (stats service not running?)" : "no data (PC asleep or off)");
    return;
  }
  char v[112], a[24], b[24], c[24], d[24];
  snprintf(v, sizeof v, "%s | %s | %s | %s", orDash(pcStat("cpu_load"), a, sizeof a, "%.0f %%"),
           orDash(pcStat("cpu_clock"), b, sizeof b, "%.2f GHz", 0.001), orDash(pcStat("cpu_temp"), c, sizeof c, "%.0f \u00b0C"),
           orDash(pcStat("cpu_power"), d, sizeof d, "%.0f W"));
  addField(fields, "CPU", v);

  double used = pcStat("ram_used"), freeGb = pcStat("ram_free");
  snprintf(v, sizeof v, "%s | %s", orDash(pcStat("ram_load"), a, sizeof a, "%.0f %%"),
           isnan(used) || isnan(freeGb) ? "--" : (snprintf(b, sizeof b, "%.1f / %.1f GB", used, used + freeGb), b));
  addField(fields, "RAM", v);

  static const char *const GPU_KEY[2] = {"gpu1", "gpu2"};
  static const char *const GPU_LABEL[2] = {PC_GPU1_LABEL, PC_GPU2_LABEL};
  for (int g = 0; g < 2; g++) {
    char key[16];
    snprintf(key, sizeof key, "%s_load", GPU_KEY[g]);
    double load = pcStat(key);
    snprintf(key, sizeof key, "%s_temp", GPU_KEY[g]);
    double temp = pcStat(key);
    snprintf(key, sizeof key, "%s_vram", GPU_KEY[g]);
    double vram = pcStat(key);
    snprintf(key, sizeof key, "%s_vramt", GPU_KEY[g]);
    double vramT = pcStat(key);
    snprintf(v, sizeof v, "%s | %s | %s", orDash(load, a, sizeof a, "%.0f %%"), orDash(temp, b, sizeof b, "%.0f \u00b0C"),
             isnan(vram) || isnan(vramT) ? "--" : (snprintf(c, sizeof c, "%.1f / %.0f GB", vram / 1024.0, vramT / 1024.0), c));
    addField(fields, GPU_LABEL[g], v);
  }

  double cUsed = pcStat("c_used"), cTotal = pcStat("c_total");
  if (isnan(cUsed) || isnan(cTotal) || cTotal <= 0) snprintf(v, sizeof v, "--");
  else snprintf(v, sizeof v, "%.0f %% | %.0f GB free", cUsed / cTotal * 100.0, cTotal - cUsed);
  addField(fields, "Drive " PC_DRIVE_LABEL, v);

  snprintf(v, sizeof v, "CPU %s | SYS %s", orDash(pcStat("cpu_fan"), a, sizeof a, "%.0f rpm"),
           orDash(pcStat("sys_fan"), b, sizeof b, "%.0f rpm"));
  addField(fields, "Fans", v);

  fmtRate(pcStat("net_down"), a, sizeof a);
  fmtRate(pcStat("net_up"), b, sizeof b);
  snprintf(v, sizeof v, "\u2193 %s | \u2191 %s", a, b);
  addField(fields, "Network", v);
}

static void buildEmbed(cJSON *embed, const char *footerText, bool standing) {
  uint8_t cat = panelCat(standing);
  char title[48];
  snprintf(title, sizeof title, "ESP32 PC Control | %s", CAT_LABEL[cat]);
  cJSON_AddStringToObject(embed, "title", title);
  cJSON_AddNumberToObject(embed, "color", 0x5865F2);
  cJSON *fields = cJSON_AddArrayToObject(embed, "fields");
  char v[128];

  addField(fields, "PC", (pcState() == PC_ON) ? "on" : (pcState() == PC_OFF) ? "asleep" : "no host");
  if (cat == CAT_DOOR) {
    int dp = doorPressed();
    if (dp > 0) snprintf(v, sizeof v, "B%d pressed", dp);
    else snprintf(v, sizeof v, "idle");
    addField(fields, "Door remote", v);
  } else if (cat == CAT_PC) {
    if (netUp() && netIp()[0]) snprintf(v, sizeof v, "%s (%d dBm)", netIp(), netRssi());
    else snprintf(v, sizeof v, "down");
    addField(fields, "Board Wi-Fi", v);
    nightStatus(v, sizeof v);
    addField(fields, "Night mode", v);
    nightLowPowerStatus(v, sizeof v);
    addField(fields, "Low power mode", v);
    char plan[48];
    pcTextCopy("hw.plan", plan, sizeof plan);
    addField(fields, "Power plan", *plan ? plan : "--");
    addPcStatsFields(fields);
    presenceStatus(v, sizeof v);
    addField(fields, "Presence", v);
  } else if (cat == CAT_RGB) {
    char mainRule[64], ramRule[64];
    pcTextCopy("hw.rgb.main", mainRule, sizeof mainRule);
    pcTextCopy("hw.rgb.ram", ramRule, sizeof ramRule);
    addField(fields, "PcHwCtl", pcStat("hw.ok") >= 1 ? "state feed live" : "no state (not running?)");
    addField(fields, "Motherboard + ARGB", *mainRule ? mainRule : "?");
    addField(fields, "RAM", *ramRule ? ramRule : "?");
    float b = pcStat("hw.rgb.bright");
    if (isnan(b)) snprintf(v, sizeof v, "?");
    else snprintf(v, sizeof v, "%d %%", (int)lroundf(b));
    addField(fields, "Brightness", v);
    addField(fields, "Panel targets", RGB_GROUPS[rgbGroup].label);
  } else if (cat == CAT_FAN) {
    addField(fields, "PcHwCtl", pcStat("hw.ok") >= 1 ? "state feed live" : "no state (not running?)");
    for (const RgbOpt &f : FAN_SHOWN) {
      char k[32];
      snprintf(k, sizeof k, "hw.%s.pct", f.value);
      float pct = pcStat(k);
      snprintf(k, sizeof k, "hw.%s.rpm", f.value);
      float rpm = pcStat(k);
      snprintf(k, sizeof k, "hw.%s.temp", f.value);
      float temp = pcStat(k);
      snprintf(k, sizeof k, "hw.%s.ovr", f.value);
      bool ovr = pcStat(k) >= 1;   // a speed override from here or another client
      snprintf(k, sizeof k, "hw.%s.park", f.value);
      bool parked = pcStat(k) >= 1;   // GPU Zero RPM: stopped right now
      snprintf(k, sizeof k, "hw.%s.zr", f.value);
      float zr = pcStat(k);           // GPU Zero RPM setting, NaN for case fans
      if (isnan(pct)) snprintf(v, sizeof v, "?");
      else if (parked) snprintf(v, sizeof v, "stopped (Zero RPM), %.0f C", isnan(temp) ? 0.0f : temp);
      else snprintf(v, sizeof v, "%.0f %%%s, %.0f rpm, %.0f C%s", pct, ovr ? " (held)" : "", isnan(rpm) ? 0.0f : rpm,
                    isnan(temp) ? 0.0f : temp, isnan(zr) ? "" : zr >= 1 ? ", ZR on" : ", ZR off");
      addField(fields, f.label, v);
    }
    float mix = pcStat("hw.mix");
    if (!isnan(mix)) { snprintf(v, sizeof v, "%.0f C", mix); addField(fields, "Mix temp", v); }
    snprintf(v, sizeof v, "%s, hold %d min", FAN_TARGETS[fanTarget].label, FAN_HOLD_MIN[fanHold]);
    addField(fields, "Panel targets", v);
  } else if (cat == CAT_GPU) {
    addField(fields, "PcHwCtl", pcStat("hw.ok") >= 1 ? "state feed live" : "no state (not running?)");
    char t[121];
    pcTextCopy("pc.tune_profile", t, sizeof t);
    addField(fields, "Profile", *t ? t : "?");
    pcTextCopy("pc.tune_active", t, sizeof t);
    addField(fields, "On the GPU now", !*t ? "?" : !strcmp(t, "-") ? "nothing yet (stock for 20 s after start)" :
                                       !strcmp(t, "stock") ? "stock (driver defaults)" : t);
    float unstable = pcStat("pc.tune_unstable");
    if (unstable >= 1) {
      pcTextCopy("pc.tune_why", t, sizeof t);
      snprintf(v, sizeof v, "TRIPPED: %.60s. Stock until reset", *t && strcmp(t, "-") ? t : "driver crashes");
    } else {
      snprintf(v, sizeof v, isnan(unstable) || unstable < 0 ? "?" : "ok");
    }
    addField(fields, "Stability guard", v);
    float temp = pcStat("gpu1_temp"), clk = pcStat("gpu1_clock"), load = pcStat("gpu1_load");
    if (!isnan(clk)) {
      snprintf(v, sizeof v, "%.0f MHz, %.0f %%, %.0f C", clk, isnan(load) ? 0.0f : load, isnan(temp) ? 0.0f : temp);
      addField(fields, "RX 6600", v);
    }
  } else if (cat == CAT_MON) {
    int n = monCount();
    if (!n) addField(fields, "Monitors", pcStat("mon.count") == 0 ? "none answer DDC/CI" : "no data (nobody signed in?)");
    for (int i = 1; i <= n; i++) {
      char name[64], k[24];
      monLabel(i, name, sizeof name);
      snprintf(k, sizeof k, "mon.%d.power", i);
      float power = pcStat(k);
      snprintf(k, sizeof k, "mon.%d.bright", i);
      float bright = pcStat(k);
      if (isnan(power) || power < 0) snprintf(v, sizeof v, "no DDC answer");
      else if (power < 1) snprintf(v, sizeof v, "off");
      else if (isnan(bright) || bright < 0) snprintf(v, sizeof v, "on");
      else snprintf(v, sizeof v, "on, %.0f %%", bright);
      addField(fields, name, v);
    }
    char t[64];
    monTargetLabel(t, sizeof t);
    addField(fields, "Panel targets", t);
  } else if (cat == CAT_AI) {
    char w1[32], w2[32];
    char modelBuf[64];
    pcTextCopy("ai.model_name", modelBuf, sizeof modelBuf);
    const char *model = *modelBuf ? modelBuf : aiField("model", w1, sizeof w1);
    addField(fields, "Model", *model ? model : "?");
    char phase[48];
    pcTextCopy("ai.phase_name", phase, sizeof phase);
    addField(fields, "Phase", *phase ? phase : "?");
    aiField("ctx", w1, sizeof w1);
    aiField("want", w2, sizeof w2);
    if (!w2[0]) snprintf(v, sizeof v, "?");
    else if (!strcmp(w1, "-")) snprintf(v, sizeof v, "next load %s", w2);
    else snprintf(v, sizeof v, "%.12s (next load %.12s)", w1, w2);
    addField(fields, "Context", v);
    aiField("idle", w1, sizeof w1);
    double unloadIn = pcStat("ai.unload_in_s");
    if (!w1[0] || !strcmp(w1, "-")) snprintf(v, sizeof v, "?");
    else if (atoi(w1) == 0) snprintf(v, sizeof v, "off");
    else if (!isnan(unloadIn) && unloadIn > 0)
      snprintf(v, sizeof v, "after %s min (in %d:%02d)", w1, (int)unloadIn / 60, (int)unloadIn % 60);
    else snprintf(v, sizeof v, "after %s min idle", w1);
    addField(fields, "Auto-unload", v);
    addField(fields, "Keep awake", aiField("keep", w1, sizeof w1)[0] ? w1 : "?");
    aiField("down", w1, sizeof w1);
    if (!aiStatus[0]) snprintf(v, sizeof v, "unknown: %.50s", aiStatusErr[0] ? aiStatusErr : "no status yet");
    else if (!strcmp(w1, "none")) snprintf(v, sizeof v, "all running");
    else snprintf(v, sizeof v, "down: %s", w1);
    addField(fields, "Services", v);
    aiField("gw", w1, sizeof w1);   // the on-demand gateway: asleep is normal
    if (!strcmp(w1, "asleep")) addField(fields, "Gateway", "asleep (on demand)");
    else if (!strcmp(w1, "awake")) addField(fields, "Gateway", "awake");
    else if (w1[0] && strcmp(w1, "-")) addField(fields, "Gateway", w1);
    aiField("last", w1, sizeof w1);
    if (w1[0] && strcmp(w1, "-")) addField(fields, "Last action", w1);
    double vram = pcStat("ai.vram_mb"), temp = pcStat("ai.gpu_temp");
    if (!isnan(vram)) {
      if (!isnan(temp)) snprintf(v, sizeof v, "%.0f MB, %.0f C", vram, temp);
      else snprintf(v, sizeof v, "%.0f MB", vram);
      addField(fields, "VRAM", v);
    }
  } else if (cat == CAT_BOARD) {
    uint32_t s = nowMs() / 1000;
    snprintf(v, sizeof v, "%lu:%02lu:%02lu", (unsigned long)(s / 3600), (unsigned long)((s / 60) % 60), (unsigned long)(s % 60));
    addField(fields, "Uptime", v);
    if (netUp() && netIp()[0]) snprintf(v, sizeof v, "%s (%d dBm)", netIp(), netRssi());
    else snprintf(v, sizeof v, "down");
    addField(fields, "Wi-Fi", v);
    snprintf(v, sizeof v, "%u KB free, largest %u KB", (unsigned)(heap_caps_get_free_size(MALLOC_CAP_INTERNAL) / 1024),
             (unsigned)(heap_caps_get_largest_free_block(MALLOC_CAP_INTERNAL) / 1024));
    addField(fields, "Internal RAM", v);
    snprintf(v, sizeof v, "%u KB free", (unsigned)(heap_caps_get_free_size(MALLOC_CAP_SPIRAM) / 1024));
    addField(fields, "PSRAM", v);
    addField(fields, "Last restart", resetReasonText());
    if (ledMode() == LED_OFF) snprintf(v, sizeof v, "off");
    else if (nightEngaged() || (nightLowPowerOn() && !nightLowPowerPcOnly()))
      snprintf(v, sizeof v, "on, max %u %% (%s: %d %%)", (unsigned)ledBrightness(), nightEngaged() ? "night" : "low power",
               NIGHT_STATUS_LED_PCT);
    else snprintf(v, sizeof v, "on, max %u %%", (unsigned)ledBrightness());
    addField(fields, "Status LED", v);
  } else {
    for (int i = 0; i < N_PANELS; i++) {
      char name[12];
      snprintf(name, sizeof name, "Panel %d", i + 1);
      snprintf(v, sizeof v, "%s, %u %%", screensForce[i] == FACE_NONE ? "auto" : faceLabel(screensForce[i]), backlightPct(i));
      addField(fields, name, v);
    }
    char nightDisp[40], lowDisp[32];
    snprintf(nightDisp, sizeof nightDisp, "night mode (%d %%, PC-off screens)", NIGHT_PANEL_PCT);
    snprintf(lowDisp, sizeof lowDisp, "low power mode (%d %%)", NIGHT_PANEL_PCT);
    addField(fields, "Displays", backlightForcedOff() ? "off" : backlightIsIdle() ? "dark (PC asleep)" :
                                 nightEngaged() ? nightDisp : nightLowPowerOn() && !nightLowPowerPcOnly() ? lowDisp : "on");
  }

  const char *ft = (footerText && footerText[0]) ? footerText :
                   lastPanelResult[0] ? lastPanelResult :
                   standing ? "Owner only" : "Panel closes by itself after 2 minutes";
  cJSON *footer = cJSON_AddObjectToObject(embed, "footer");
  cJSON_AddStringToObject(footer, "text", ft);
}

static void confirmRow(cJSON *comps, const char *label, const char *id, int style) {
  BtnList l;
  l.add(label, id, style);
  l.add("Cancel", "refresh", 2);
  addButtonGrid(comps, l);
}

static void buildComponents(cJSON *data, PanelView view, bool standing) {
  cJSON *comps = cJSON_AddArrayToObject(data, "components");
  switch (view) {
    case PANEL_CONFIRM_RESET: confirmRow(comps, "Yes, reset", "reset_confirm", 4); return;
    case PANEL_CONFIRM_SLEEP: confirmRow(comps, "Yes, sleep", "sleep_confirm", 2); return;
    case PANEL_CONFIRM_RESTART: confirmRow(comps, "Yes, restart", "restart_confirm", 4); return;
    case PANEL_CONFIRM_SHUTDOWN: confirmRow(comps, "Yes, shut down", "shutdown_confirm", 4); return;
    case PANEL_CONFIRM_HIBERNATE: confirmRow(comps, "Yes, hibernate", "hibernate_confirm", 2); return;
    case PANEL_CONFIRM_REBOOT: confirmRow(comps, "Yes, restart board", "reboot_confirm", 4); return;
    case PANEL_CONFIRM_AI_FORCE: confirmRow(comps, "Yes, force unload", "ai_force_confirm", 4); return;
    case PANEL_CONFIRM_AI_RELOAD: confirmRow(comps, "Yes, reload", "ai_reload_confirm", 4); return;
    case PANEL_CONFIRM_AI_GATEWAY: confirmRow(comps, "Yes, sleep gateway", "ai_gw_confirm", 4); return;
    case PANEL_NORMAL: break;
  }

  // row 1: the category dropdown, with Refresh and (the /actions panel only)
  // Close at its end; the tab's dropdowns and buttons follow, 5 rows at most
  uint8_t cat = panelCat(standing);
  cJSON *sel = cJSON_CreateObject();
  cJSON_AddNumberToObject(sel, "type", 3);
  cJSON_AddStringToObject(sel, "custom_id", "cat");
  cJSON *opts = cJSON_AddArrayToObject(sel, "options");
  for (int i = 0; i < CAT_COUNT; i++) {
    cJSON *op = cJSON_CreateObject();
    cJSON_AddStringToObject(op, "label", CAT_LABEL[i]);
    cJSON_AddStringToObject(op, "value", CAT_ID[i]);
    if (i == cat) cJSON_AddBoolToObject(op, "default", true);
    addItem(opts, op);
  }
  for (int i = 0; i < (standing ? 1 : 2); i++) {
    cJSON *op = cJSON_CreateObject();
    cJSON_AddStringToObject(op, "label", i ? "Close" : "Refresh");
    cJSON_AddStringToObject(op, "value", i ? "close" : "refresh");
    addItem(opts, op);
  }
  cJSON *catRow = addRow(comps);
  if (!catRow) {
    cJSON_Delete(sel);
    return;
  }
  cJSON_AddItemToArray(catRow, sel);

  static const char *const CHECK = "\xE2\x9C\x93 ";   // U+2713: a toggle that is on
  char label[32];
  BtnList l;
  if (cat == CAT_DOOR) {
    // 3 rows: tabs, doors 1-2, doors 3-4
    for (int i = 1; i <= 4; i++) {
      char id[8];
      snprintf(label, sizeof label, "Door %d", i);
      snprintf(id, sizeof id, "door_%d", i);
      l.add(label, id, 1);
    }
    addButtonGrid(comps, l, 2);
  } else if (cat == CAT_PC) {
    // 5 rows: tabs, then 12 buttons (11 while the PC has hibernate off)
    l.add("Wake PC", "wake", 3);
    l.add("Lock", "lock", 1);
    l.add("Sleep", "sleep", 2);
    if (powerHibernateOn() != 0) l.add("Hibernate", "hibernate", 2);
    l.add("Restart", "restart", 4);
    l.add("Shut down", "shutdown", 4);
    l.add("PC reset", "reset", 4);
    l.add("Screenshot", "shot", 2);
    snprintf(label, sizeof label, "%sPresence", presenceEnabled() ? CHECK : "");
    l.add(label, "presence", presenceEnabled() ? 1 : 2);
    snprintf(label, sizeof label, "%sAuto night", nightEnabled() ? CHECK : "");
    l.add(label, "night", nightEnabled() ? 1 : 2);
    l.add(nightEngaged() ? "End night" : "Night now", "night_now", nightEngaged() ? 3 : 2);
    snprintf(label, sizeof label, "%s%s", nightLowPowerOn() ? CHECK : "", nightLowPowerPcOnly() ? "Low: PC" : "Low power");
    l.add(label, "lowpower", nightLowPowerOn() ? 1 : 2);
    addButtonGrid(comps, l);
  } else if (cat == CAT_RGB) {
    // 5 rows: tabs, mode, color, brightness, target group
    addRgbRows(comps);
    for (int i = 0; i < RGB_N(RGB_GROUPS); i++) {
      char bid[16];
      snprintf(bid, sizeof bid, "rgbg_%s", RGB_GROUPS[i].value);
      snprintf(label, sizeof label, "%s%s", i == rgbGroup ? CHECK : "", RGB_GROUPS[i].label);
      l.add(label, bid, i == rgbGroup ? 1 : 2);
    }
    addButtonGrid(comps, l, l.n <= BTN_PER_ROW ? BTN_PER_ROW : l.n > 5 ? 5 : l.n);   // one row: the tab has no room for two
  } else if (cat == CAT_FAN) {
    // 5 rows: tabs, target, speed, curve, Hold / Auto
    addFanRows(comps);
    snprintf(label, sizeof label, "Hold: %d min", FAN_HOLD_MIN[fanHold]);
    l.add(label, "fan_hold", 2);
    l.add("Fans: auto", "fan_release", 1);
    addButtonGrid(comps, l);
  } else if (cat == CAT_GPU) {
    // 3 rows: tabs, profile picker, Reset stability
    addTuneSelect(comps);
    bool tripped = pcStat("pc.tune_unstable") >= 1;
    l.add("Reset stability", "tune_stable", tripped ? 4 : 2);
    addButtonGrid(comps, l);
  } else if (cat == CAT_MON) {
    // 5 rows: tabs, target, brightness, then power: each monitor, All on / off
    addMonRows(comps);
    addMonButtons(l);
    addButtonGrid(comps, l);
  } else if (cat == CAT_AI) {
    // 5 rows: tabs, then 12 buttons
    addAiButtons(l);
    addButtonGrid(comps, l);
  } else if (cat == CAT_BOARD) {
    // 4 rows: tabs, status LED brightness, then 4 buttons
    addLedSelect(comps);
    bool ledOn = ledMode() != LED_OFF;
    snprintf(label, sizeof label, "%sStatus LED", ledOn ? CHECK : "");
    l.add(label, "led_toggle", ledOn ? 1 : 2);
    l.add("Reboot board", "reboot", 4);
    l.add("Weather \xE2\x86\xBB", "wx_refresh", 2);
    l.add("Discord \xE2\x86\xBB", "dc_reconnect", 2);
    addButtonGrid(comps, l);
  } else {
    // 5 rows, all dropdowns: tabs, 3 screen pickers, brightness
    for (int i = 0; i < N_PANELS; i++) addFaceSelect(comps, i);
    addBrightnessSelect(comps);
  }
}

// 4 = reply with a new (ephemeral) panel; 7 = update the panel the button is
// on, sent as an edit after ackButton() so slow actions don't time out
// A confirm button shown on the standing panel: controlPanelSync leaves the
// message alone until then, or its refresh edit wipes the button
static uint32_t ctlConfirmUntilMs;

static void sendPanelResponse(const char *id, const char *token, int callbackType, bool standing, PanelView view, const char *footerText) {
  if (standing) ctlConfirmUntilMs = view != PANEL_NORMAL ? (nowMs() + CONTROL_PANEL_CONFIRM_MS) | 1 : 0;
  bool edit = callbackType == 7 && DISCORD_APP_ID[0];
  cJSON *root = cJSON_CreateObject();
  cJSON *data = root;
  if (!edit) {
    cJSON_AddNumberToObject(root, "type", callbackType);
    data = cJSON_AddObjectToObject(root, "data");
  }
  if (callbackType == 4) {
    cJSON_AddNumberToObject(data, "flags", 64); // ephemeral
  }
  cJSON *embeds = cJSON_AddArrayToObject(data, "embeds");
  cJSON *embed = cJSON_CreateObject();
  buildEmbed(embed, footerText, standing);
  addItem(embeds, embed);
  buildComponents(data, view, standing);

  char *body = cJSON_PrintUnformatted(root);
  cJSON_Delete(root);

  char path[640];
  if (edit) snprintf(path, sizeof path, "/webhooks/%s/%s/messages/@original", DISCORD_APP_ID, token);
  else snprintf(path, sizeof path, "/interactions/%s/%s/callback", id, token);
  rest(edit ? "PATCH" : "POST", path, body);
  free(body);
}

// "Got it, the message will change": Discord's 3 s deadline met before any work
static void ackButton(const char *id, const char *token) {
  // the interaction id is a snowflake: when Discord made it, ms since 2015
  int64_t madeMs = (int64_t)(strtoull(id, nullptr, 10) >> 22) + 1420070400000LL;
  struct timeval tv;
  gettimeofday(&tv, nullptr);
  int64_t lateMs = (int64_t)tv.tv_sec * 1000 + tv.tv_usec / 1000 - madeMs;
  uint32_t t0 = nowMs();
  char path[640];
  snprintf(path, sizeof path, "/interactions/%s/%s/callback", id, token);
  int code = rest("POST", path, "{\"type\":6}");
  logMsg("discord: button reached the board %lld ms after the click, answered in %lu ms (%d)",
         (long long)lateMs, (unsigned long)(nowMs() - t0), code);
}

// A panel action only waits for the PC to accept the command; the state it
// changes reaches the board 1-3 s later (PcHwCtl's state file, then the PC's
// next poll and tick), so the panel is drawn once more a few seconds after.
// One pending redraw: a newer click replaces it. Uses the click's token, which
// can edit the message for 15 minutes (standing panel included).
static struct {
  bool pending, standing;
  uint32_t atMs;
  char token[256];
} panelLater;

static void panelRefreshLater(bool standing, const char *token) {
  if (!DISCORD_APP_ID[0] || !token || !token[0]) return;
  panelLater.pending = true;
  panelLater.standing = standing;
  panelLater.atMs = nowMs() + 3000;
  snprintf(panelLater.token, sizeof panelLater.token, "%s", token);
}

static void aiRefreshStatus();
static void panelLaterService() {
  if (!panelLater.pending || (int32_t)(nowMs() - panelLater.atMs) < 0) return;
  panelLater.pending = false;
  if (panelLater.standing && ctlConfirmUntilMs) return;   // a confirm is up; its timeout redraws the panel
  if (panelCat(panelLater.standing) == CAT_AI) aiRefreshStatus();
  sendPanelResponse("", panelLater.token, 7, panelLater.standing, PANEL_NORMAL, lastPanelResult);
}

static uint32_t ctlLastCrc;      // the panel last sent, its clock left out
static volatile uint32_t lastInteractionMs;   // any button, menu or slash command (0 = none yet)
static uint32_t ctlRetryAtMs;    // after a rate limit (429): no edits until then

// The panel's text without the footer's clock, which changes every time
static uint32_t panelCrc(const char *body) {
  const char *t = strstr(body, "updated ");
  if (!t) return esp_rom_crc32_le(0, (const uint8_t *)body, strlen(body));
  uint32_t crc = esp_rom_crc32_le(0, (const uint8_t *)body, t - body);
  t += 8 + 8;   // "updated " + "HH:MM:SS"
  return esp_rom_crc32_le(crc, (const uint8_t *)t, strlen(t));
}

// Post the standing panel in #control, or bring the one there up to date.
// Called every CONTROL_PANEL_REFRESH_MS while live; skips the edit when only the
// clock would change, unless force.
// Discord limits edits to messages older than an hour (error 30046): when an
// edit is refused (rate limited), the panel is posted anew, and the old one
// deleted only once the new one is there.
static void controlPanelSync(bool force) {
  if (!DISCORD_CH_CONTROL[0]) return;
  if (ctlConfirmUntilMs) {
    if ((int32_t)(nowMs() - ctlConfirmUntilMs) < 0) return;
    ctlConfirmUntilMs = 0;   // unanswered: the normal panel goes back
    force = true;
  }
  if (!force && ctlRetryAtMs && (int32_t)(nowMs() - ctlRetryAtMs) < 0) return;
  char footer[48] = "Owner only";
  struct tm t;
  if (boardLocalTime(&t))
    snprintf(footer, sizeof footer, "Owner only | updated %02d:%02d:%02d", t.tm_hour, t.tm_min, t.tm_sec);
  cJSON *root = cJSON_CreateObject();
  cJSON *embeds = cJSON_AddArrayToObject(root, "embeds");
  cJSON *embed = cJSON_CreateObject();
  buildEmbed(embed, footer, true);
  addItem(embeds, embed);
  buildComponents(root, PANEL_NORMAL, true);
  char *body = cJSON_PrintUnformatted(root);
  cJSON_Delete(root);
  if (!body) return;
  uint32_t crc = panelCrc(body);
  if (!force && ctlMsgId[0] && crc == ctlLastCrc) {
    free(body);
    return;
  }

  char path[128];
  char oldId[24] = "";   // to delete once the new panel is posted
  if (ctlMsgId[0]) {
    snprintf(path, sizeof path, "/channels/%s/messages/%s", DISCORD_CH_CONTROL, ctlMsgId);
    int code = rest("PATCH", path, body);
    if (code == 404) ctlMsgId[0] = 0;   // deleted: post a new one
    if (code >= 200 && code < 300) ctlLastCrc = crc;
    ctlRetryAtMs = 0;
    if (code == 429 || code == 400 || code == 403) {
      // edits refused (30046 and the like): a new panel instead
      logMsg("discord: control panel edit refused (%d), posting a new one", code);
      snprintf(oldId, sizeof oldId, "%s", ctlMsgId);
      ctlMsgId[0] = 0;
    }
  }
  if (!ctlMsgId[0]) {
    const size_t respCap = 8192;
    char *resp = (char *)heap_caps_malloc(respCap, MALLOC_CAP_SPIRAM);
    if (!resp) { free(body); return; }
    snprintf(path, sizeof path, "/channels/%s/messages", DISCORD_CH_CONTROL);
    int code = rest("POST", path, body, resp, respCap);
    cJSON *r = code >= 200 && code < 300 ? cJSON_Parse(resp) : nullptr;
    cJSON *jid = r ? cJSON_GetObjectItem(r, "id") : nullptr;
    if (jid && cJSON_IsString(jid)) {
      snprintf(ctlMsgId, sizeof ctlMsgId, "%s", jid->valuestring);
      nvs_handle_t h;
      if (nvs_open("discord", NVS_READWRITE, &h) == ESP_OK) {
        nvs_set_str(h, "ctl_ch", DISCORD_CH_CONTROL);
        nvs_set_str(h, "ctl_msg", ctlMsgId);
        nvs_commit(h);
        nvs_close(h);
      }
      ctlLastCrc = crc;
      logMsg("discord: control panel posted");
      if (oldId[0]) {
        snprintf(path, sizeof path, "/channels/%s/messages/%s", DISCORD_CH_CONTROL, oldId);
        int dc = rest("DELETE", path, "");
        logMsg("discord: old control panel %s", dc >= 200 && dc < 300 ? "deleted" : "not deleted");
      }
    } else if (oldId[0]) {
      // the new one did not go out: keep the old one, try again in 30 s
      snprintf(ctlMsgId, sizeof ctlMsgId, "%s", oldId);
      ctlRetryAtMs = nowMs() + 30000;
      logMsg("discord: new control panel not posted (%d), the old one stays", code);
    }
    cJSON_Delete(r);
    free(resp);
  }
  free(body);
}

static void loadControlPanelId() {
  nvs_handle_t h;
  if (nvs_open("discord", NVS_READONLY, &h) != ESP_OK) return;
  char ch[24] = "";
  size_t len = sizeof ch;
  if (nvs_get_str(h, "ctl_ch", ch, &len) == ESP_OK && !strcmp(ch, DISCORD_CH_CONTROL)) {
    len = sizeof ctlMsgId;
    if (nvs_get_str(h, "ctl_msg", ctlMsgId, &len) != ESP_OK) ctlMsgId[0] = 0;
  }
  nvs_close(h);
}

static void replyEphemeralText(const char *id, const char *token, const char *text) {
  cJSON *root = cJSON_CreateObject();
  cJSON_AddNumberToObject(root, "type", 4);
  cJSON *data = cJSON_AddObjectToObject(root, "data");
  cJSON_AddStringToObject(data, "content", text);
  cJSON_AddNumberToObject(data, "flags", 64);
  char *body = cJSON_PrintUnformatted(root);
  cJSON_Delete(root);

  char path[640];
  snprintf(path, sizeof path, "/interactions/%s/%s/callback", id, token);
  rest("POST", path, body);
  free(body);
}

// One LocalAIHost command from a tab button; the footer gets its answer
static void aiAction(const char *cmd, const char *what) {
  char reply[121];
  bool ok = aiRun(cmd, 12000, reply, sizeof reply);
  if (ok) snprintf(lastPanelResult, sizeof lastPanelResult, "%.80s%s", what, strstr(reply, "started") ? " (started)" : "");
  else snprintf(lastPanelResult, sizeof lastPanelResult, "%.50s failed: %.60s", what, !strncmp(reply, "err ", 4) ? reply + 4 : reply);
  logMsg("discord: ai %s -> %s", cmd, reply);
  if (ok) discordPost(DC_PC, "Local Agent Control", lastPanelResult, 0x5865F2);
}

// Local Agent Control buttons; true when cid was one of them
static bool aiButton(const char *cid, const char *id, const char *token, bool standing) {
  if (strncmp(cid, "ai_", 3)) return false;
  struct Confirm { const char *cid; PanelView view; const char *ask; };
  static const Confirm CONFIRMS[] = {
    {"ai_force", PANEL_CONFIRM_AI_FORCE, "Force unload the model? A running request is cut off."},
    {"ai_reload", PANEL_CONFIRM_AI_RELOAD, "Reload the model? A running request is cut off."},
    {"ai_gw_sleep", PANEL_CONFIRM_AI_GATEWAY, "Put the gateway to sleep? An agent run is active and gets cut off."}};
  for (const Confirm &c : CONFIRMS) {
    if (strcmp(cid, c.cid)) continue;
    // sleeping an idle gateway needs no question: only an agent run is lost
    if (c.view == PANEL_CONFIRM_AI_GATEWAY && !(pcStat("ai.agent") >= 1)) { cid = "ai_gw_confirm"; break; }
    sendPanelResponse(id, token, 7, standing, c.view, c.ask);
    return true;
  }

  struct Act { const char *cid, *cmd, *what; };
  static const Act ACTS[] = {
    {"ai_load", "model load", "Model load"},
    {"ai_unload", "model unload", "Model unload"},
    {"ai_force_confirm", "model unload force", "Model force unload"},
    {"ai_reload_confirm", "model reload", "Model reload"},
    {"ai_warm", "gateway warm", "Gateway cache warm-up"},
    {"ai_ctx_default", "model ctx default", "Context 128K"},
    {"ai_ctx_heavy", "model ctx heavy", "Context 256K"},
    {"ai_gw_confirm", "stop gateway", "Gateway asleep (a bot message wakes it)"},
    {"ai_gw_wake", "start gateway", "Gateway waking (~2 min to Discord-ready)"},
    {"ai_webui", "restart webui", "Web UI restart"},
    {"ai_proxy", "restart wake-proxy", "Wake proxy restart"},
    {"ai_guard", "guard check", "Guard check"}};
  char cmd[40], what[48], w[8];
  cmd[0] = 0;
  for (const Act &a : ACTS)
    if (!strcmp(cid, a.cid)) { snprintf(cmd, sizeof cmd, "%s", a.cmd); snprintf(what, sizeof what, "%s", a.what); }
  if (!strcmp(cid, "ai_idle")) {
    bool off = atoi(aiField("idle", w, sizeof w)) == 0 && w[0] && strcmp(w, "-");
    if (off) snprintf(cmd, sizeof cmd, "model idle %d", aiIdleOn);
    else snprintf(cmd, sizeof cmd, "model idle 0");
    if (off) snprintf(what, sizeof what, "Auto-unload after %d min", aiIdleOn);
    else snprintf(what, sizeof what, "Auto-unload off");
  } else if (!strcmp(cid, "ai_keep")) {
    bool on = !strcmp(aiField("keep", w, sizeof w), "on");
    snprintf(cmd, sizeof cmd, "model keepawake %s", on ? "off" : "on");
    snprintf(what, sizeof what, "Keep awake %s", on ? "off" : "on");
  }
  if (!cmd[0]) {
    snprintf(lastPanelResult, sizeof lastPanelResult, "Unknown button");
  } else {
    aiAction(cmd, what);
    panelRefreshLater(standing, token);   // status again once the service moved
  }
  sendPanelResponse(id, token, 7, standing, PANEL_NORMAL, lastPanelResult);
  return true;
}

// PC GPU Tuning tab (PcHwCtl `tune`, docs/ipc.md#gpu-tuning there). The
// profile names come from the PC in pieces (pc.tune_list0..n-1, "|" between
// names: a text stat holds 120 bytes); "stock" is the driver's defaults.
static int tuneProfiles(char *buf, size_t cap, const char *names[], int maxNames) {
  buf[0] = 0;
  float nf = pcStat("pc.tune_list_n");
  int n = isnan(nf) ? 0 : (int)nf;
  size_t len = 0;
  for (int i = 0; i < n && i < 4; i++) {
    char k[20];
    snprintf(k, sizeof k, "pc.tune_list%d", i);
    if (len && len + 1 < cap) buf[len++] = '|';
    pcTextCopy(k, buf + len, cap - len);
    len = strlen(buf);
  }
  int count = 0;
  for (char *p = buf; *p && count < maxNames;) {
    names[count++] = p;
    char *bar = strchr(p, '|');
    if (!bar) break;
    *bar = 0;
    p = bar + 1;
  }
  return count;
}

static void addTuneSelect(cJSON *comps) {
  static char buf[4 * 121 + 4];   // the panel is built on the bot task only
  const char *names[25];          // a Discord select holds 25 options
  int n = tuneProfiles(buf, sizeof buf, names, 25);
  char cur[121], ph[100];
  pcTextCopy("pc.tune_profile", cur, sizeof cur);
  if (!n) {
    snprintf(ph, sizeof ph, "No profile list from the PC yet");
  } else {
    snprintf(ph, sizeof ph, "Profile: %.80s", *cur ? cur : "?");
  }
  cJSON *sel = cJSON_CreateObject();
  cJSON_AddNumberToObject(sel, "type", 3);
  cJSON_AddStringToObject(sel, "custom_id", "tune_p");
  cJSON_AddStringToObject(sel, "placeholder", ph);
  cJSON *arr = cJSON_AddArrayToObject(sel, "options");
  for (int i = 0; i < n; i++) {
    cJSON *op = cJSON_CreateObject();
    cJSON_AddStringToObject(op, "label", names[i]);
    cJSON_AddStringToObject(op, "value", names[i]);
    if (!strcmp(names[i], cur)) cJSON_AddBoolToObject(op, "default", true);
    addItem(arr, op);
  }
  if (!n) {   // Discord refuses a select with no options
    cJSON *op = cJSON_CreateObject();
    cJSON_AddStringToObject(op, "label", "(waiting for the PC)");
    cJSON_AddStringToObject(op, "value", "-");
    addItem(arr, op);
    cJSON_AddBoolToObject(sel, "disabled", true);
  }
  addItem(addRow(comps), sel);
}

// GPU tab picks and buttons; true when cid was one of them
static bool tuneInteraction(const char *cid, cJSON *jVal, const char *id, const char *token, bool standing) {
  if (strncmp(cid, "tune_", 5)) return false;
  const char *val = jVal && cJSON_IsString(jVal) ? jVal->valuestring : "";
  char cmd[128] = "", what[128] = "";
  if (!strcmp(cid, "tune_p") && val[0] && strcmp(val, "-")) {
    // only a name the PC listed: the select's value comes back from Discord
    static char buf[4 * 121 + 4];
    const char *names[25];
    int n = tuneProfiles(buf, sizeof buf, names, 25);
    for (int i = 0; i < n; i++)
      if (!strcmp(val, names[i])) {
        snprintf(cmd, sizeof cmd, "tune set %.100s", names[i]);
        snprintf(what, sizeof what, "GPU profile: %.100s", names[i]);
      }
    if (!cmd[0]) snprintf(lastPanelResult, sizeof lastPanelResult, "Unknown profile, refresh the panel");
  } else if (!strcmp(cid, "tune_stable")) {
    snprintf(cmd, sizeof cmd, "tune stable");
    snprintf(what, sizeof what, "GPU stability guard reset, profile reapplied");
  }
  if (cmd[0]) {
    char reply[96];
    bool ok = hwRun(cmd, 8000, reply, sizeof reply);   // tune set applies through ADL before it answers
    if (ok) snprintf(lastPanelResult, sizeof lastPanelResult, "%.110s", what);
    else snprintf(lastPanelResult, sizeof lastPanelResult, "%.56s failed: %.56s", what, !strncmp(reply, "err ", 4) ? reply + 4 : reply);
    logMsg("discord: %s -> %s", cmd, reply);
    if (ok) {
      discordPost(DC_PC, "PC GPU Tuning", what, 0xED7D31);
      panelRefreshLater(standing, token);
    }
  }
  sendPanelResponse(id, token, 7, standing, PANEL_NORMAL, lastPanelResult);
  return true;
}

// Fan tab selects and buttons; true when cid was one of them
static bool fanInteraction(const char *cid, cJSON *jVal, const char *id, const char *token, bool standing) {
  if (strncmp(cid, "fan_", 4)) return false;
  const char *val = jVal && cJSON_IsString(jVal) ? jVal->valuestring : "";
  const char *f = FAN_TARGETS[fanTarget].value, *label = FAN_TARGETS[fanTarget].label;
  char cmd[64] = "", what[64];
  if (!strcmp(cid, "fan_target")) {
    for (int i = 0; i < RGB_N(FAN_TARGETS); i++)
      if (!strcmp(val, FAN_TARGETS[i].value)) fanTarget = (uint8_t)i;
    snprintf(lastPanelResult, sizeof lastPanelResult, "Fan picks now go to %s", FAN_TARGETS[fanTarget].label);
  } else if (!strcmp(cid, "fan_hold")) {
    fanHold = (uint8_t)((fanHold + 1) % RGB_N(FAN_HOLD_MIN));
    snprintf(lastPanelResult, sizeof lastPanelResult, "Speed picks now hold %d min", FAN_HOLD_MIN[fanHold]);
  } else if (!strcmp(cid, "fan_pct")) {
    int pct = atoi(val);
    if (pct < 20) pct = 20;
    if (pct > 100) pct = 100;
    snprintf(cmd, sizeof cmd, "fan set %s %d %d", f, pct, FAN_HOLD_MIN[fanHold] * 60);
    snprintf(what, sizeof what, "%s: %d %% for %d min", label, pct, FAN_HOLD_MIN[fanHold]);
  } else if (!strcmp(cid, "fan_curve")) {
    for (const RgbOpt &c : FAN_CURVES)
      if (!strcmp(val, c.value)) {
        snprintf(cmd, sizeof cmd, "fan curve %s %s", f, c.value);
        snprintf(what, sizeof what, "%s: curve %s", label, c.value);
      }
  } else if (!strcmp(cid, "fan_zr")) {
    for (const RgbOpt &z : FAN_ZERO_RPM)
      if (!strcmp(val, z.value) && !strncmp(f, "gpu-", 4)) {
        snprintf(cmd, sizeof cmd, "fan zerorpm %s %s", f, z.value);
        snprintf(what, sizeof what, "%s: Zero RPM %s", label, z.value);
      }
  } else if (!strcmp(cid, "fan_release")) {
    snprintf(cmd, sizeof cmd, "fan release %s", f);
    snprintf(what, sizeof what, "%s back to PcHwCtl curves", label);
  }
  if (cmd[0] && !strcmp(f, "case")) {
    // not a PcHwCtl key: the same command for each case fan, one post
    const char *at = strstr(cmd, " case");   // "fan set case 40 900" -> "fan set " + key + " 40 900"
    bool all = true;
    char one[64], reply[96];
    for (const char *key : FAN_CASE_KEYS) {
      snprintf(one, sizeof one, "%.*s %s%s", (int)(at - cmd), cmd, key, at + 5);
      bool ok = hwRun(one, 3000, reply, sizeof reply);
      logMsg("discord: %s -> %s", one, reply);
      if (!ok) {
        snprintf(lastPanelResult, sizeof lastPanelResult, "%.56s failed: %.56s", what, !strncmp(reply, "err ", 4) ? reply + 4 : reply);
        all = false;
        break;
      }
    }
    if (all) {
      snprintf(lastPanelResult, sizeof lastPanelResult, "%.100s", what);
      discordPost(DC_PC, "PC Fan Control", what, 0x1ABC9C);
      panelRefreshLater(standing, token);
    }
  } else if (cmd[0] && rgbCommand(cmd, what)) panelRefreshLater(standing, token);
  sendPanelResponse(id, token, 7, standing, PANEL_NORMAL, lastPanelResult);
  return true;
}

// One monitor command from a panel pick; the footer gets the PC's answer
static bool monCommand(const char *cmd, const char *what) {
  char reply[96];
  bool ok = monRun(cmd, 5000, reply, sizeof reply);
  if (ok) snprintf(lastPanelResult, sizeof lastPanelResult, "%.100s", what);
  else snprintf(lastPanelResult, sizeof lastPanelResult, "%.56s failed: %.56s", what, !strncmp(reply, "err ", 4) ? reply + 4 : reply);
  logMsg("discord: mon %s -> %s", cmd, reply);
  if (ok) discordPost(DC_PC, "PC Monitor Control", what, 0x3498DB);
  return ok;
}

// Monitor tab selects and buttons; true when cid was one of them
static bool monInteraction(const char *cid, cJSON *jVal, const char *id, const char *token, bool standing) {
  if (strncmp(cid, "mon_", 4)) return false;
  const char *val = jVal && cJSON_IsString(jVal) ? jVal->valuestring : "";
  char t[64], target[12], cmd[48] = "", what[96];
  monTargetLabel(t, sizeof t);
  if (monTarget && monTarget <= monCount()) snprintf(target, sizeof target, "%d", monTarget);
  else snprintf(target, sizeof target, "all");
  if (!strcmp(cid, "mon_target")) {
    monTarget = !strcmp(val, "all") ? 0 : (uint8_t)atoi(val);
    if (monTarget > monCount()) monTarget = 0;
    monTargetLabel(t, sizeof t);
    snprintf(lastPanelResult, sizeof lastPanelResult, "Monitor picks now go to %s", t);
  } else if (!strcmp(cid, "mon_bright")) {
    int pct = atoi(val);
    if (pct < 0) pct = 0;
    if (pct > 100) pct = 100;
    snprintf(cmd, sizeof cmd, "bright %s %d", target, pct);
    snprintf(what, sizeof what, "%s: brightness %d %%", t, pct);
  } else if (!strcmp(cid, "mon_on") || !strcmp(cid, "mon_off")) {
    bool on = !strcmp(cid, "mon_on");
    // Windows' own display off: every display at once, any input wakes them
    snprintf(cmd, sizeof cmd, "power all %s", on ? "on" : "off");
    snprintf(what, sizeof what, "All screens %s", on ? "on" : "off");
  } else if (!strncmp(cid, "mon_pw_", 7)) {
    // one monitor through its own power method in PcHwCtl; on unless it is on now
    int n = atoi(cid + 7);
    if (n >= 1 && n <= monCount()) {
      bool on = monPower(n) != 1;   // unknown: on, harmless for one that is lit
      char name[64];
      monLabel(n, name, sizeof name);
      snprintf(cmd, sizeof cmd, "power %d %s", n, on ? "on" : "off");
      snprintf(what, sizeof what, "%s: %s", name, on ? "on" : "off");
    } else {
      snprintf(lastPanelResult, sizeof lastPanelResult, "Monitor %d is gone, refreshed", n);
    }
  } else if (!strcmp(cid, "mon_ton") || !strcmp(cid, "mon_toff")) {
    bool on = !strcmp(cid, "mon_ton");
    snprintf(cmd, sizeof cmd, "power %s %s", target, on ? "on" : "off");
    snprintf(what, sizeof what, "%s: %s", t, on ? "on" : "off");
  }
  if (cmd[0] && monCommand(cmd, what)) panelRefreshLater(standing, token);
  sendPanelResponse(id, token, 7, standing, PANEL_NORMAL, lastPanelResult);
  return true;
}

// Close: the button, or the tab dropdown's Close entry (the /actions panel)
static bool ixIsClose(cJSON *data) {
  cJSON *jCid = data ? cJSON_GetObjectItem(data, "custom_id") : nullptr;
  if (!jCid || !cJSON_IsString(jCid)) return false;
  if (!strcmp(jCid->valuestring, "close")) return true;
  if (strcmp(jCid->valuestring, "cat")) return false;
  cJSON *jVals = cJSON_GetObjectItem(data, "values");
  cJSON *jVal = jVals && cJSON_IsArray(jVals) ? cJSON_GetArrayItem(jVals, 0) : nullptr;
  return jVal && cJSON_IsString(jVal) && !strcmp(jVal->valuestring, "close");
}

static void onInteraction(cJSON *d) {
  cJSON *jId = cJSON_GetObjectItem(d, "id");
  cJSON *jToken = cJSON_GetObjectItem(d, "token");
  const char *id = (jId && jId->valuestring) ? jId->valuestring : "";
  const char *token = (jToken && jToken->valuestring) ? jToken->valuestring : "";

  const char *user = "";
  cJSON *member = cJSON_GetObjectItem(d, "member");
  if (member) {
    cJSON *mUser = cJSON_GetObjectItem(member, "user");
    if (mUser) {
      cJSON *uId = cJSON_GetObjectItem(mUser, "id");
      if (uId && uId->valuestring) user = uId->valuestring;
    }
  }
  if (!user[0]) {
    cJSON *u = cJSON_GetObjectItem(d, "user");
    if (u) {
      cJSON *uId = cJSON_GetObjectItem(u, "id");
      if (uId && uId->valuestring) user = uId->valuestring;
    }
  }

  if (strcmp(user, DISCORD_OWNER_ID) != 0) {
    replyEphemeralText(id, token, "Not allowed.");
    return;
  }

  cJSON *jType = cJSON_GetObjectItem(d, "type");
  int type = jType ? jType->valueint : 0;
  cJSON *data = cJSON_GetObjectItem(d, "data");

  // a button on the standing #control panel, not on an /actions panel
  cJSON *msg = cJSON_GetObjectItem(d, "message");
  cJSON *jMid = msg ? cJSON_GetObjectItem(msg, "id") : nullptr;
  bool standing = ctlMsgId[0] && jMid && cJSON_IsString(jMid) && !strcmp(jMid->valuestring, ctlMsgId);

  if (type == 2) { // slash command
    cJSON *jName = data ? cJSON_GetObjectItem(data, "name") : nullptr;
    const char *name = (jName && jName->valuestring) ? jName->valuestring : "";
    if (!strcmp(name, "actions")) {
      char oldToken[sizeof panelToken];
      bool hadOld = panelActive;
      snprintf(oldToken, sizeof oldToken, "%s", panelToken);
      snprintf(panelToken, sizeof panelToken, "%s", token);
      panelTouchedMs = panelOpenedMs = nowMs();
      panelActive = true;
      lastPanelResult[0] = 0;
      // deferred by ackInteraction when the app id is known: edit it, else answer
      sendPanelResponse(id, token, DISCORD_APP_ID[0] ? 7 : 4, false, PANEL_NORMAL, nullptr);
      if (hadOld && oldToken[0] && DISCORD_APP_ID[0]) {
        char delPath[640];
        snprintf(delPath, sizeof delPath, "/webhooks/%s/%s/messages/@original", DISCORD_APP_ID, oldToken);
        rest("DELETE", delPath, "");
      }
    } else {
      replyEphemeralText(id, token, "Unknown command.");
    }
  } else if (type == 3) { // button
    cJSON *jCid = data ? cJSON_GetObjectItem(data, "custom_id") : nullptr;
    const char *cid = (jCid && jCid->valuestring) ? jCid->valuestring : "";
    if (ixIsClose(data) && !standing) {
      cJSON *r = cJSON_CreateObject();
      cJSON_AddNumberToObject(r, "type", 6); // DEFERRED_UPDATE_MESSAGE
      char *body = cJSON_PrintUnformatted(r);
      cJSON_Delete(r);

      char path[640];
      snprintf(path, sizeof path, "/interactions/%s/%s/callback", id, token);
      rest("POST", path, body);
      free(body);

      const char *delToken = token[0] ? token : panelToken;
      if (DISCORD_APP_ID[0] && delToken[0]) {
        char delPath[640];
        snprintf(delPath, sizeof delPath, "/webhooks/%s/%s/messages/@original", DISCORD_APP_ID, delToken);
        rest("DELETE", delPath, "");
      }
      panelActive = false;
      panelToken[0] = 0;
      lastPanelResult[0] = 0;
      return;
    }

    if (!standing) panelTouchedMs = nowMs();   // acknowledged already (ackInteraction)

    cJSON *jVals = data ? cJSON_GetObjectItem(data, "values") : nullptr;
    cJSON *jVal = (jVals && cJSON_IsArray(jVals)) ? cJSON_GetArrayItem(jVals, 0) : nullptr;
    if (jVal && cJSON_IsString(jVal) && !strcmp(cid, "led_bright")) {
      int v = atoi(jVal->valuestring);
      if (v < 10) v = 10;
      if (v > 100) v = 100;
      ledBrightnessSet((uint8_t)v);
      ledSettingsSave();
      snprintf(lastPanelResult, sizeof lastPanelResult, "Status LED max %d %%", v);
      sendPanelResponse(id, token, 7, standing, PANEL_NORMAL, lastPanelResult);
      return;
    }
    if (jVal && cJSON_IsString(jVal) && !strncmp(cid, "face_", 5)) {
      // Display tab: a screen picked for one panel (`face` command, kept across restarts)
      char cmd[32];
      snprintf(cmd, sizeof cmd, "face %s %s", cid + 5, jVal->valuestring);
      runAndGetFirstLine(cmd, lastPanelResult, sizeof lastPanelResult);
      sendPanelResponse(id, token, 7, standing, PANEL_NORMAL, lastPanelResult);
      return;
    }
    if (jVal && cJSON_IsString(jVal) && !strcmp(cid, "bright")) {
      int v = atoi(jVal->valuestring);
      char ignore[64];
      if (v <= 0) {
        runAndGetFirstLine("display off", lastPanelResult, sizeof lastPanelResult);
      } else {
        char cmd[24];
        snprintf(cmd, sizeof cmd, "bl all %d", v);
        runAndGetFirstLine("display on", ignore, sizeof ignore);
        runAndGetFirstLine(cmd, ignore, sizeof ignore);
        snprintf(lastPanelResult, sizeof lastPanelResult, "Brightness %d %% on every panel", v);
      }
      sendPanelResponse(id, token, 7, standing, PANEL_NORMAL, lastPanelResult);
      return;
    }
    if (fanInteraction(cid, jVal, id, token, standing)) return;
    if (tuneInteraction(cid, jVal, id, token, standing)) return;
    if (monInteraction(cid, jVal, id, token, standing)) return;
    if (jVal && cJSON_IsString(jVal) && !strncmp(cid, "rgb_", 4)) {
      // RGB tab picks: the footer says whether PcHwCtl took it; the new state
      // shows on the redraw a few seconds later
      const char *val = jVal->valuestring, *g = RGB_GROUPS[rgbGroup].value;
      char cmd[64] = "", what[64];
      if (!strcmp(cid, "rgb_mode")) {
        if (!strcmp(val, "auto")) {
          snprintf(cmd, sizeof cmd, "rgb release %s", g);
          snprintf(what, sizeof what, "RGB %s back to PcHwCtl rules", g);
        } else if (!strcmp(val, "static") || !strcmp(val, "breathing")) {
          snprintf(cmd, sizeof cmd, "rgb mode %s %s %s", g, val, rgbColor);
          snprintf(what, sizeof what, "RGB %s: %s %s", g, val, rgbColorLabel(rgbColor));
        } else {
          snprintf(cmd, sizeof cmd, "rgb mode %s %.12s", g, val);
          snprintf(what, sizeof what, "RGB %s: %.12s", g, val);
        }
        rgbBreathing = !strcmp(val, "breathing");
      } else if (!strcmp(cid, "rgb_color") && val[0] == '#' && strlen(val) == 7) {
        snprintf(rgbColor, sizeof rgbColor, "%s", val);
        const char *mode = rgbBreathing ? "breathing" : "static";
        snprintf(cmd, sizeof cmd, "rgb mode %s %s %s", g, mode, rgbColor);
        snprintf(what, sizeof what, "RGB %s: %s %s", g, mode, rgbColorLabel(rgbColor));
      } else if (!strcmp(cid, "rgb_bright")) {
        int bright = atoi(val);
        if (bright < 0) bright = 0;
        if (bright > 100) bright = 100;
        snprintf(cmd, sizeof cmd, "rgb brightness %d", bright);
        snprintf(what, sizeof what, "RGB brightness %d %%", bright);
      }
      if (cmd[0] && rgbCommand(cmd, what)) panelRefreshLater(standing, token);
      sendPanelResponse(id, token, 7, standing, PANEL_NORMAL, lastPanelResult);
      return;
    }
    if (jVal && cJSON_IsString(jVal) && !strcmp(cid, "cat") && !strcmp(jVal->valuestring, "refresh")) {
      if (panelCat(standing) == CAT_AI) aiRefreshStatus();
      snprintf(lastPanelResult, sizeof lastPanelResult, "Refreshed");
      sendPanelResponse(id, token, 7, standing, PANEL_NORMAL, "Refreshed");
      return;
    }
    for (int i = 0; jVal && cJSON_IsString(jVal) && !strcmp(cid, "cat") && i < CAT_COUNT; i++) {
      if (!strcmp(jVal->valuestring, CAT_ID[i])) {
        panelCat(standing) = (uint8_t)i;
        lastPanelResult[0] = 0;
        if (i == CAT_AI) aiRefreshStatus();
        sendPanelResponse(id, token, 7, standing, PANEL_NORMAL, nullptr);
        return;
      }
    }

    if (aiButton(cid, id, token, standing)) {
      // handled
    } else if (!strncmp(cid, "rgbg_", 5)) {
      for (int i = 0; i < RGB_N(RGB_GROUPS); i++)
        if (!strcmp(cid + 5, RGB_GROUPS[i].value)) rgbGroup = (uint8_t)i;
      snprintf(lastPanelResult, sizeof lastPanelResult, "RGB picks now go to %s", RGB_GROUPS[rgbGroup].label);
      sendPanelResponse(id, token, 7, standing, PANEL_NORMAL, lastPanelResult);
    } else if (!strcmp(cid, "refresh")) {
      if (panelCat(standing) == CAT_AI) aiRefreshStatus();
      snprintf(lastPanelResult, sizeof lastPanelResult, "Refreshed");
      sendPanelResponse(id, token, 7, standing, PANEL_NORMAL, "Refreshed");
    } else if (!strcmp(cid, "lock")) {
      runAndGetFirstLine("power lock", lastPanelResult, sizeof lastPanelResult);
      if (!lastPanelResult[0]) snprintf(lastPanelResult, sizeof lastPanelResult, "Lock sent to the PC");
      sendPanelResponse(id, token, 7, standing, PANEL_NORMAL, lastPanelResult);
    } else if (!strcmp(cid, "night")) {
      // night mode's state belongs to the main loop (nightPoll): changed there
      char ignore[64];
      runAndGetFirstLine(nightEnabled() ? "night off" : "night on", ignore, sizeof ignore);
      char win[40];
      nightWindowText(win, sizeof win);
      if (nightEnabled()) snprintf(lastPanelResult, sizeof lastPanelResult, "Night mode on: %s without input", win);
      else snprintf(lastPanelResult, sizeof lastPanelResult, "Night mode off");
      sendPanelResponse(id, token, 7, standing, PANEL_NORMAL, lastPanelResult);
    } else if (!strcmp(cid, "led_toggle")) {
      bool off = ledMode() != LED_OFF;
      ledModeSet(off ? LED_OFF : LED_AUTO);
      ledSettingsSave();
      snprintf(lastPanelResult, sizeof lastPanelResult, "Status LED %s", off ? "off" : "on");
      sendPanelResponse(id, token, 7, standing, PANEL_NORMAL, lastPanelResult);
    } else if (!strcmp(cid, "presence")) {
      bool on = !presenceEnabled();
      char ignore[64];
      runAndGetFirstLine(on ? "presence on" : "presence off", ignore, sizeof ignore);   // changed in the main loop
      snprintf(lastPanelResult, sizeof lastPanelResult, "%s",
               on ? "Presence detection on: desk checks by the camera again" : "Presence detection off: no camera checks; night mode goes by input alone");
      sendPanelResponse(id, token, 7, standing, PANEL_NORMAL, lastPanelResult);
    } else if (!strcmp(cid, "lowpower")) {
      bool on = !nightLowPowerOn() || nightLowPowerPcOnly();   // the desk rule's PC-only one: full mode by hand
      char ignore[64];
      runAndGetFirstLine(on ? "night low on" : "night low off", ignore, sizeof ignore);
      snprintf(lastPanelResult, sizeof lastPanelResult, "%s",
               on ? "Low power mode on: Lasso night config, LEDs, panels and status LED dimmed" : "Low power mode off");
      sendPanelResponse(id, token, 7, standing, PANEL_NORMAL, lastPanelResult);
    } else if (!strcmp(cid, "night_now")) {
      bool start = !nightEngaged();
      char ignore[64];
      runAndGetFirstLine(start ? "night start" : "night end", ignore, sizeof ignore);
      snprintf(lastPanelResult, sizeof lastPanelResult, "%s",
               start ? "Night mode started: input on the PC or End ends it" : "Night mode ended");
      sendPanelResponse(id, token, 7, standing, PANEL_NORMAL, lastPanelResult);
    } else if (!strcmp(cid, "shot")) {
      runAndGetFirstLine("screenshot", lastPanelResult, sizeof lastPanelResult);
      sendPanelResponse(id, token, 7, standing, PANEL_NORMAL, lastPanelResult);
    } else if (!strcmp(cid, "reboot")) {
      sendPanelResponse(id, token, 7, standing, PANEL_CONFIRM_REBOOT, "Restart the board? (the PC is not touched)");
    } else if (!strcmp(cid, "reboot_confirm")) {
      snprintf(lastPanelResult, sizeof lastPanelResult, "Board restarting, back in ~30 s");
      sendPanelResponse(id, token, 7, standing, PANEL_NORMAL, lastPanelResult);
      logMsg("discord: board restart requested");
      runOnMainLoop("reboot");
    } else if (!strcmp(cid, "wx_refresh")) {
      runAndGetFirstLine("weather refresh", lastPanelResult, sizeof lastPanelResult);
      sendPanelResponse(id, token, 7, standing, PANEL_NORMAL, lastPanelResult);
    } else if (!strcmp(cid, "dc_reconnect")) {
      snprintf(lastPanelResult, sizeof lastPanelResult, "Reconnecting to Discord");
      sendPanelResponse(id, token, 7, standing, PANEL_NORMAL, lastPanelResult);
      requestReconnect = true;
    } else if (!strcmp(cid, "reset")) {
      sendPanelResponse(id, token, 7, standing, PANEL_CONFIRM_RESET, "Reset the PC?");
    } else if (!strcmp(cid, "reset_confirm")) {
      runAndGetFirstLine("reset", lastPanelResult, sizeof lastPanelResult);
      sendPanelResponse(id, token, 7, standing, PANEL_NORMAL, lastPanelResult);
    } else if (!strcmp(cid, "wake")) {
      runAndGetFirstLine("wake", lastPanelResult, sizeof lastPanelResult);
      sendPanelResponse(id, token, 7, standing, PANEL_NORMAL, lastPanelResult);
    } else if (!strcmp(cid, "sleep")) {
      sendPanelResponse(id, token, 7, standing, PANEL_CONFIRM_SLEEP, "Put PC to sleep?");
    } else if (!strcmp(cid, "sleep_confirm")) {
      runAndGetFirstLine("power sleep", lastPanelResult, sizeof lastPanelResult);
      sendPanelResponse(id, token, 7, standing, PANEL_NORMAL, lastPanelResult);
    } else if (!strcmp(cid, "restart")) {
      sendPanelResponse(id, token, 7, standing, PANEL_CONFIRM_RESTART, "Restart the PC?");
    } else if (!strcmp(cid, "restart_confirm")) {
      runAndGetFirstLine("power restart", lastPanelResult, sizeof lastPanelResult);
      sendPanelResponse(id, token, 7, standing, PANEL_NORMAL, lastPanelResult);
    } else if (!strcmp(cid, "shutdown")) {
      sendPanelResponse(id, token, 7, standing, PANEL_CONFIRM_SHUTDOWN, "Shut down the PC?");
    } else if (!strcmp(cid, "shutdown_confirm")) {
      runAndGetFirstLine("power shutdown", lastPanelResult, sizeof lastPanelResult);
      sendPanelResponse(id, token, 7, standing, PANEL_NORMAL, lastPanelResult);
    } else if (!strcmp(cid, "hibernate")) {
      sendPanelResponse(id, token, 7, standing, PANEL_CONFIRM_HIBERNATE, "Hibernate the PC?");
    } else if (!strcmp(cid, "hibernate_confirm")) {
      runAndGetFirstLine("power hibernate", lastPanelResult, sizeof lastPanelResult);
      sendPanelResponse(id, token, 7, standing, PANEL_NORMAL, lastPanelResult);
    } else if (!strncmp(cid, "door_", 5)) {
      char cmd[32];
      snprintf(cmd, sizeof cmd, "door %s", cid + 5);
      runAndGetFirstLine(cmd, lastPanelResult, sizeof lastPanelResult);
      sendPanelResponse(id, token, 7, standing, PANEL_NORMAL, lastPanelResult);
    }
  }
}

// ---- gateway ----
static void sendJson(cJSON *root) {
  char *s = cJSON_PrintUnformatted(root);
  if (s) {
    if (ws && esp_websocket_client_is_connected(ws)) {
      esp_websocket_client_send_text(ws, s, strlen(s), pdMS_TO_TICKS(2000));
    }
    free(s);
  }
}

static void heartbeat() {
  cJSON *d = cJSON_CreateObject();
  cJSON_AddNumberToObject(d, "op", 1);
  if (seq >= 0) {
    cJSON_AddNumberToObject(d, "d", seq);
  } else {
    cJSON_AddNullToObject(d, "d");
  }
  sendJson(d);
  cJSON_Delete(d);
  lastBeat = nowMs();
  gotAck = false;
}

static void heartbeatService() {
  if (!heartbeatMs || nowMs() - lastBeat < heartbeatMs) return;
  static bool closeSent;   // bot task only
  if (gotAck) {
    closeSent = false;
    heartbeat();
    return;
  }
  lastBeat = nowMs();   // one try per interval: every 20 ms the close frames fill the TCP buffer and the next one blocks for good
  if (!closeSent) {
    closeSent = true;
    logMsg("discord: no heartbeat ACK, reconnecting");
    if (ws) esp_websocket_client_close(ws, pdMS_TO_TICKS(1000));
    return;
  }
  // a close frame ends the client's own pings, so a server that stays silent
  // leaves it "connected" for good: drop it, the bot loop starts a new one
  closeSent = false;
  logMsg("discord: no answer to the close, new gateway client");
  if (ws) esp_websocket_client_destroy(ws);
  ws = nullptr;
  ready = false;
  heartbeatMs = 0;
  gotAck = true;
}

// ---- Agent Bridge channels ----
// The PC's Discord Agent Bridge (E:\Discord Agent Bridge) runs a second
// gateway session on this bot's token. It relays Claude CLI in
// DISCORD_CH_CLAUDE and agy in DISCORD_CH_AGY, owns every slash command but
// /actions and every "ab:" custom_id, and reacts U+1F440 to each owner message
// it takes. The board only tells the owner when a message there can't get
// through: "PC is off" at once, or "Agent bridge unreachable" when the PC is on
// but no reaction comes within 20 s. A notice carries the footer
// "auto-delete 300s": the board deletes it after 300 s, and the bridge's
// startup sweep deletes any the board lost to a reboot (keep that format).
static const char *const BRIDGE_CH[2] = {DISCORD_CH_CLAUDE, DISCORD_CH_AGY};
static const char *const BRIDGE_CH_NAME[2] = {"claude", "agy"};
constexpr uint32_t BRIDGE_WAIT_MS = 20000;      // the bridge's reaction, or the notice
constexpr uint32_t BRIDGE_GAP_MS = 60000;       // one notice per channel this often at most
constexpr int BRIDGE_NOTICE_TTL_S = 300;
static bool bridgeOn() { return DISCORD_CH_CLAUDE[0] || DISCORD_CH_AGY[0]; }
static char selfId[24];                         // the bot's user id, from READY (websocket task)

struct BridgeEv { uint8_t react; int8_t ch; char msg[24]; };   // owner message, or our own reaction
static QueueHandle_t bridgeQueue;               // websocket task -> bot task
struct BridgeSlot { char msg[24]; int8_t ch; uint32_t atMs; };
static BridgeSlot bridgeWait[4], bridgeNotice[4];   // (bot task only)
static uint32_t bridgeLastNoticeMs[2];

static int bridgeChIndex(const char *id) {
  for (int i = 0; i < 2; i++)
    if (BRIDGE_CH[i][0] && id && !strcmp(id, BRIDGE_CH[i])) return i;
  return -1;
}

static BridgeSlot *bridgeFree(BridgeSlot *ring) {   // an empty slot, else the oldest
  BridgeSlot *old = &ring[0];
  for (int i = 0; i < 4; i++) {
    if (!ring[i].msg[0]) return &ring[i];
    if ((int32_t)(ring[i].atMs - old->atMs) < 0) old = &ring[i];
  }
  return old;
}

// Interactions the bridge answers: no reply and no ack from the board, or
// the board's answer would beat the bridge's
static bool bridgeOwnsInteraction(cJSON *d) {
  cJSON *jType = cJSON_GetObjectItem(d, "type"), *data = cJSON_GetObjectItem(d, "data");
  int type = jType ? jType->valueint : 0;
  if (type == 4) return true;   // autocomplete: the board has none
  if (type == 2) {
    cJSON *jName = data ? cJSON_GetObjectItem(data, "name") : nullptr;
    return !jName || !cJSON_IsString(jName) || strcmp(jName->valuestring, "actions");
  }
  if (type == 3 || type == 5) {
    cJSON *jCid = data ? cJSON_GetObjectItem(data, "custom_id") : nullptr;
    return jCid && cJSON_IsString(jCid) && !strncmp(jCid->valuestring, "ab:", 3);
  }
  return false;
}

// Guild message events (intents 1536, only while a bridge channel is set) are
// most of the gateway traffic: each #logging batch comes back as
// MESSAGE_CREATE. One outside the bridge channels is skipped before the full
// parse; only its sequence number is read. False: parse it as usual.
static bool bridgeSkipFrame(const char *js) {
  if (!strstr(js, "\"t\":\"MESSAGE_")) return false;
  char q[28];
  const char *const keep[3] = {BRIDGE_CH[0], BRIDGE_CH[1], DISCORD_CH_ACT};
  for (int i = 0; i < 3; i++) {
    if (!keep[i][0]) continue;
    snprintf(q, sizeof q, "\"%s\"", keep[i]);
    if (strstr(js, q)) return false;
  }
  const char *sp = strstr(js, "\"s\":"), *dp = strstr(js, "\"d\":");
  if (!sp || (dp && dp < sp)) return false;   // not the top-level key for sure: full parse
  char *end;
  long v = strtol(sp + 4, &end, 10);
  if (end == sp + 4) return false;
  seq = (int32_t)v;
  return true;
}

// MESSAGE_CREATE / MESSAGE_REACTION_ADD in a bridge channel (websocket task)
static void bridgeGatewayEvent(const char *t, cJSON *data) {
  if (!bridgeQueue || !data) return;
  cJSON *jCh = cJSON_GetObjectItem(data, "channel_id");
  int ch = bridgeChIndex(jCh && cJSON_IsString(jCh) ? jCh->valuestring : nullptr);
  if (ch < 0) return;
  BridgeEv e = {};
  e.ch = (int8_t)ch;
  cJSON *jMsg;
  if (!strcmp(t, "MESSAGE_CREATE")) {
    cJSON *author = cJSON_GetObjectItem(data, "author");
    cJSON *aId = author ? cJSON_GetObjectItem(author, "id") : nullptr;
    if (!aId || !cJSON_IsString(aId) || strcmp(aId->valuestring, DISCORD_OWNER_ID)) return;
    jMsg = cJSON_GetObjectItem(data, "id");
  } else if (!strcmp(t, "MESSAGE_REACTION_ADD")) {
    cJSON *uId = cJSON_GetObjectItem(data, "user_id");
    cJSON *emoji = cJSON_GetObjectItem(data, "emoji");
    cJSON *eName = emoji ? cJSON_GetObjectItem(emoji, "name") : nullptr;
    bool mine = selfId[0] && uId && cJSON_IsString(uId) && !strcmp(uId->valuestring, selfId);
    bool eyes = eName && cJSON_IsString(eName) && !strcmp(eName->valuestring, "\xF0\x9F\x91\x80");   // U+1F440
    if (!mine || !eyes) {
      logMsg("discord: #%s reaction ignored (%s, emoji %s)", BRIDGE_CH_NAME[ch],
             !selfId[0] ? "own id unknown" : mine ? "ours" : "someone else's", eyes ? "eyes" : "other");
      return;
    }
    e.react = 1;
    jMsg = cJSON_GetObjectItem(data, "message_id");
  } else {
    return;
  }
  if (!jMsg || !cJSON_IsString(jMsg)) return;
  strlcpy(e.msg, jMsg->valuestring, sizeof e.msg);
  logMsg("discord: #%s %s %s", BRIDGE_CH_NAME[ch], e.react ? "bridge reacted to" : "owner message", e.msg);
  xQueueSend(bridgeQueue, &e, 0);
}

static void bridgeNoticePost(int ch, bool pcOff) {
  const char *title = pcOff ? "PC is off" : "Agent bridge unreachable";
  if (bridgeLastNoticeMs[ch] && nowMs() - bridgeLastNoticeMs[ch] < BRIDGE_GAP_MS) {
    logMsg("discord: #%s notice \"%s\" held back (one a minute)", BRIDGE_CH_NAME[ch], title);
    return;
  }
  bridgeLastNoticeMs[ch] = nowMs() | 1;
  cJSON *root = cJSON_CreateObject();
  cJSON *embeds = cJSON_AddArrayToObject(root, "embeds");
  cJSON *embed = cJSON_CreateObject();
  cJSON_AddStringToObject(embed, "title", title);
  cJSON_AddStringToObject(embed, "description", pcOff ? "Your message was not delivered. Wake the PC from #control."
                                                      : "PC is on but the bridge service is not answering.");
  cJSON_AddNumberToObject(embed, "color", 0xED4245);
  char foot[32];
  snprintf(foot, sizeof foot, "auto-delete %ds", BRIDGE_NOTICE_TTL_S);   // the bridge's sweep parses this
  cJSON *footer = cJSON_AddObjectToObject(embed, "footer");
  cJSON_AddStringToObject(footer, "text", foot);
  addItem(embeds, embed);
  char *body = cJSON_PrintUnformatted(root);
  cJSON_Delete(root);
  if (!body) return;
  static char *out = (char *)psramCalloc(4096);
  char path[96];
  snprintf(path, sizeof path, "/channels/%.30s/messages", BRIDGE_CH[ch]);
  int code = rest("POST", path, body, out, out ? 4096 : 0);
  free(body);
  logMsg("discord: #%s notice \"%s\" -> %d", BRIDGE_CH_NAME[ch], title, code);
  if (code < 200 || code >= 300 || !out) return;
  cJSON *m = cJSON_Parse(out);
  cJSON *jId = m ? cJSON_GetObjectItem(m, "id") : nullptr;
  if (jId && cJSON_IsString(jId)) {
    BridgeSlot *n = bridgeFree(bridgeNotice);
    strlcpy(n->msg, jId->valuestring, sizeof n->msg);
    n->ch = (int8_t)ch;
    n->atMs = nowMs();
  }
  cJSON_Delete(m);
}

// Bot task: owner messages wait for the bridge's reaction; notices expire
static void bridgeService() {
  if (!bridgeQueue) return;
  BridgeEv e;
  while (xQueueReceive(bridgeQueue, &e, 0) == pdTRUE) {
    if (e.react) {
      for (BridgeSlot &w : bridgeWait)
        if (w.msg[0] && !strcmp(w.msg, e.msg)) w.msg[0] = 0;
    } else if (pcState() != PC_ON) {
      bridgeNoticePost(e.ch, true);
    } else {
      BridgeSlot *w = bridgeFree(bridgeWait);
      strlcpy(w->msg, e.msg, sizeof w->msg);
      w->ch = e.ch;
      w->atMs = nowMs();
    }
  }
  for (BridgeSlot &w : bridgeWait) {
    if (!w.msg[0] || nowMs() - w.atMs < BRIDGE_WAIT_MS) continue;
    w.msg[0] = 0;
    bridgeNoticePost(w.ch, pcState() != PC_ON);
  }
  for (BridgeSlot &n : bridgeNotice) {
    if (!n.msg[0] || nowMs() - n.atMs < (uint32_t)BRIDGE_NOTICE_TTL_S * 1000) continue;
    char path[160];
    snprintf(path, sizeof path, "/channels/%.30s/messages/%.30s", BRIDGE_CH[n.ch], n.msg);
    n.msg[0] = 0;
    rest("DELETE", path, "");   // 404 (someone deleted it already) is fine
  }
}

// ---- watch-button relay ----
// Buttons on a phone or watch (e.g. Notify for Xiaomi) POST to a Discord
// webhook in DISCORD_CH_ACT with the content "!act <name> <ACT_KEY>". The
// board reads it from the gateway (MESSAGE_CONTENT intent, needed because a
// webhook message never mentions the bot), runs the named action, logs the
// result and deletes the message (the bot needs Manage Messages there). Any
// message in the channel without the right key is deleted unrun.
struct ActDef { const char *name, *cmd; };
static const ActDef ACTS[] = {
    {"wake", "wake"},              {"sleep", "power sleep"},       {"lock", "power lock"},
    {"shot", "screenshot"},        {"display_off", "display off"}, {"display_on", "display on"},
    {"hibernate", "power hibernate"}, {"restart", "power restart"}, {"shutdown", "power shutdown"}};
constexpr int ACT_COUNT = sizeof ACTS / sizeof ACTS[0];
static bool actOn() { return DISCORD_CH_ACT[0] && ACT_KEY[0]; }

struct ActEv { int8_t act; char msg[24]; };   // act -1: delete only
static QueueHandle_t actQueue;                // websocket task -> bot task

static bool actKeyMatches(const char *k, size_t n) {   // constant time over the key
  size_t want = strlen(ACT_KEY);
  uint8_t diff = n != want;
  for (size_t i = 0; i < want; i++) diff |= (uint8_t)(ACT_KEY[i] ^ (i < n ? k[i] : 0));
  return !diff;
}

// MESSAGE_CREATE in DISCORD_CH_ACT (websocket task)
static void actGatewayEvent(cJSON *data) {
  if (!actQueue || !data) return;
  cJSON *jCh = cJSON_GetObjectItem(data, "channel_id");
  if (!jCh || !cJSON_IsString(jCh) || strcmp(jCh->valuestring, DISCORD_CH_ACT)) return;
  cJSON *jMsg = cJSON_GetObjectItem(data, "id");
  cJSON *author = cJSON_GetObjectItem(data, "author");
  cJSON *aId = author ? cJSON_GetObjectItem(author, "id") : nullptr;
  if (!jMsg || !cJSON_IsString(jMsg)) return;
  if (selfId[0] && aId && cJSON_IsString(aId) && !strcmp(aId->valuestring, selfId)) return;   // our own
  ActEv e = {};
  e.act = -1;
  strlcpy(e.msg, jMsg->valuestring, sizeof e.msg);
  cJSON *jText = cJSON_GetObjectItem(data, "content");
  const char *t = jText && cJSON_IsString(jText) ? jText->valuestring : "";
  if (!strncmp(t, "!act ", 5)) {
    const char *name = t + 5, *sp = strchr(name, ' ');
    if (sp) {
      const char *key = sp + 1;
      size_t kn = strcspn(key, " \r\n");
      bool keyOk = actKeyMatches(key, kn);
      for (int i = 0; keyOk && i < ACT_COUNT; i++)
        if (strlen(ACTS[i].name) == (size_t)(sp - name) && !strncmp(name, ACTS[i].name, sp - name)) e.act = (int8_t)i;
      if (!keyOk) logMsg("discord: #act wrong key, message deleted unrun");
      else if (e.act < 0) logMsg("discord: #act unknown action \"%.*s\"", (int)(sp - name) > 20 ? 20 : (int)(sp - name), name);
    }
  }
  if (!t[0]) logMsg("discord: #act message with no content (Message Content intent off?)");
  xQueueSend(actQueue, &e, 0);
}

// Bot task: run, log, delete
static void actService() {
  if (!actQueue) return;
  ActEv e;
  while (xQueueReceive(actQueue, &e, 0) == pdTRUE) {
    if (e.act >= 0) {
      char out[96];
      runAndGetFirstLine(ACTS[e.act].cmd, out, sizeof out);
      logMsg("discord: #act %s -> %s", ACTS[e.act].name, out);
    }
    char path[160];
    snprintf(path, sizeof path, "/channels/%.30s/messages/%.30s", DISCORD_CH_ACT, e.msg);
    int code = rest("DELETE", path, "");
    if (code == 403) logMsg("discord: #act can't delete messages: give the bot Manage Messages in that channel");
  }
}

// Guild message events the board reads: the bridge channels and #act
static bool guildMsgsOn() { return bridgeOn() || actOn(); }

// ---- interaction queue ----
// Gateway events arrive in the websocket task, which only copies each
// interaction into ixQueue. The bot task acknowledges it at once (Discord's
// 3 s deadline), then handles it; while a handler waits on the PC it keeps
// acknowledging new ones and sending heartbeats (discordWaitTick). So the
// websocket is never held up by a slow command, and every REST call runs in
// the bot task on its one TLS client.
#define IX_QUEUE_DEPTH 6
static QueueHandle_t ixQueue;             // char * JSON copies in PSRAM
struct IxPending { char *json; bool handle; };
static IxPending ixPending[IX_QUEUE_DEPTH];
static int ixPendingCount;

static void ixEnqueue(cJSON *d) {
  char *text = cJSON_PrintUnformatted(d);
  if (!text) return;
  size_t n = strlen(text) + 1;
  char *copy = (char *)heap_caps_malloc(n, MALLOC_CAP_SPIRAM);
  if (copy) memcpy(copy, text, n);
  free(text);
  if (!copy || !ixQueue || xQueueSend(ixQueue, &copy, 0) != pdTRUE) {
    logMsg("discord: interaction dropped (queue full or no memory)");
    heap_caps_free(copy);
  }
}

static const char *ixUser(cJSON *d) {
  cJSON *member = cJSON_GetObjectItem(d, "member");
  cJSON *u = member ? cJSON_GetObjectItem(member, "user") : cJSON_GetObjectItem(d, "user");
  cJSON *uId = u ? cJSON_GetObjectItem(u, "id") : nullptr;
  return uId && cJSON_IsString(uId) ? uId->valuestring : "";
}

// The 3 s answer; false when that answer was the whole reply
static bool ackInteraction(cJSON *d) {
  cJSON *jId = cJSON_GetObjectItem(d, "id"), *jToken = cJSON_GetObjectItem(d, "token");
  const char *id = jId && cJSON_IsString(jId) ? jId->valuestring : "";
  const char *token = jToken && cJSON_IsString(jToken) ? jToken->valuestring : "";
  if (strcmp(ixUser(d), DISCORD_OWNER_ID) != 0) {
    replyEphemeralText(id, token, "Not allowed.");
    return false;
  }
  if (!DISCORD_APP_ID[0]) return true;   // no app id, no edits: the handler answers in place
  cJSON *jType = cJSON_GetObjectItem(d, "type");
  cJSON *data = cJSON_GetObjectItem(d, "data");
  int type = jType ? jType->valueint : 0;
  if (type == 2) {
    cJSON *jName = data ? cJSON_GetObjectItem(data, "name") : nullptr;
    if (!jName || !cJSON_IsString(jName) || strcmp(jName->valuestring, "actions")) {
      replyEphemeralText(id, token, "Unknown command.");
      return false;
    }
    char path[640];
    snprintf(path, sizeof path, "/interactions/%s/%s/callback", id, token);
    rest("POST", path, "{\"type\":5,\"data\":{\"flags\":64}}");   // "thinking", ephemeral
    return true;
  }
  if (type == 3) {
    bool close = ixIsClose(data);
    if (!close) ackButton(id, token);    // Close answers with its own deferred update
    return true;
  }
  return false;
}

// Takes new interactions off the queue and acknowledges them (bot task only)
static void ixPump() {
  heartbeatService();
  char *json;
  while (ixQueue && xQueueReceive(ixQueue, &json, 0) == pdTRUE) {
    cJSON *d = cJSON_Parse(json);
    if (ixPendingCount >= IX_QUEUE_DEPTH) {
      // backlog full: answer now rather than let Discord's 3 s run out
      cJSON *jId = d ? cJSON_GetObjectItem(d, "id") : nullptr, *jToken = d ? cJSON_GetObjectItem(d, "token") : nullptr;
      if (jId && cJSON_IsString(jId) && jToken && cJSON_IsString(jToken))
        replyEphemeralText(jId->valuestring, jToken->valuestring, "Busy, try again in a few seconds.");
      cJSON_Delete(d);
      heap_caps_free(json);
      continue;
    }
    bool handle = d && ackInteraction(d);
    cJSON_Delete(d);
    ixPending[ixPendingCount++] = {json, handle};
  }
}

void discordWaitTick() {
  if (botTaskHandle && xTaskGetCurrentTaskHandle() == botTaskHandle) ixPump();
}

static void ixService() {
  ixPump();
  while (ixPendingCount) {
    IxPending p = ixPending[0];
    memmove(ixPending, ixPending + 1, (ixPendingCount - 1) * sizeof ixPending[0]);
    ixPendingCount--;
    if (p.handle) {
      cJSON *d = cJSON_Parse(p.json);
      if (d) onInteraction(d);
      cJSON_Delete(d);
    }
    heap_caps_free(p.json);
    ixPump();
  }
}

static void identify() {
  cJSON *d = cJSON_CreateObject();
  cJSON_AddNumberToObject(d, "op", 2);
  cJSON *p = cJSON_AddObjectToObject(d, "d");
  cJSON_AddStringToObject(p, "token", DISCORD_TOKEN);
  // interactions arrive without any intent; the Agent Bridge channels need
  // GUILD_MESSAGES (1 << 9) and GUILD_MESSAGE_REACTIONS (1 << 10); #act also
  // MESSAGE_CONTENT (1 << 15, privileged: on in the Developer Portal for the bridge)
  int intents = guildMsgsOn() ? (1 << 9) | (1 << 10) : 0;
  if (actOn()) intents |= 1 << 15;
  cJSON_AddNumberToObject(p, "intents", intents);
  cJSON *props = cJSON_AddObjectToObject(p, "properties");
  cJSON_AddStringToObject(props, "os", "esp32");
  cJSON_AddStringToObject(props, "browser", NET_HOSTNAME);
  cJSON_AddStringToObject(props, "device", NET_HOSTNAME);
  sendJson(d);
  cJSON_Delete(d);
}

static void handleGatewayMessage(const char *jsonStr, size_t len) {
  if (guildMsgsOn() && bridgeSkipFrame(jsonStr)) return;
  cJSON *d = cJSON_ParseWithLength(jsonStr, len);
  if (!d) return;

  cJSON *jOp = cJSON_GetObjectItem(d, "op");
  int op = jOp ? jOp->valueint : -1;

  cJSON *jS = cJSON_GetObjectItem(d, "s");
  if (jS && !cJSON_IsNull(jS)) {
    seq = jS->valueint;
  }

  cJSON *data = cJSON_GetObjectItem(d, "d");

  switch (op) {
    case 10: { // HELLO
      cJSON *jInterval = data ? cJSON_GetObjectItem(data, "heartbeat_interval") : nullptr;
      uint32_t interval = (jInterval && jInterval->valueint > 0) ? (uint32_t)jInterval->valueint : 41250;
      lastBeat = nowMs() - esp_random() % interval; // first beat after a jittered wait
      gotAck = true;
      heartbeatMs = interval;   // last: the bot task acts on it, and must not see the old session's state
      identify();
      break;
    }
    case 11: // heartbeat ACK
      gotAck = true;
      netNoteTraffic();
      break;
    case 1: // server asks for a beat now
      heartbeat();
      break;
    case 7: // reconnect requested
    case 9: // invalid session
      logMsg("discord: gateway asks to %s", op == 7 ? "reconnect" : "start over (invalid session)");
      requestReconnect = true;
      break;
    case 0: {
      cJSON *jT = cJSON_GetObjectItem(d, "t");
      const char *t = (jT && jT->valuestring) ? jT->valuestring : "";
      if (!strcmp(t, "READY")) {
        bool first = !ready;
        ready = true;
        const char *username = "?";
        if (data) {
          cJSON *user = cJSON_GetObjectItem(data, "user");
          if (user) {
            cJSON *uName = cJSON_GetObjectItem(user, "username");
            if (uName && uName->valuestring) username = uName->valuestring;
            cJSON *uId = cJSON_GetObjectItem(user, "id");
            if (uId && cJSON_IsString(uId)) strlcpy(selfId, uId->valuestring, sizeof selfId);
          }
        }
        logMsg("discord: online as %s", username);
        static bool announced;
        if (first && !announced) {
          announced = true;
          // queued: REST runs in the bot task, not on the websocket task's stack
          discordPost(DC_PC, "ESP32 PC Control is online", (netUp() && netIp()[0]) ? netIp() : "Wi-Fi down", 0x57F287);
        }
      } else if (!strcmp(t, "MESSAGE_CREATE") || !strcmp(t, "MESSAGE_REACTION_ADD")) {
        bridgeGatewayEvent(t, data);
        if (!strcmp(t, "MESSAGE_CREATE")) actGatewayEvent(data);
      } else if (!strcmp(t, "INTERACTION_CREATE")) {
        // the Agent Bridge's commands and "ab:" components: not the board's to answer
        if (data && bridgeOwnsInteraction(data)) {
          static bool logged;
          if (!logged) {
            logged = true;
            logMsg("discord: interaction for the Agent Bridge, left to it (logged once)");
          }
          break;
        }
        // someone else's clicks never reach the queue (where they could crowd
        // out the owner's) and get no answer: Discord shows "interaction failed"
        if (data && strcmp(ixUser(data), DISCORD_OWNER_ID) != 0) {
          static uint32_t loggedMs;
          if (!loggedMs || nowMs() - loggedMs > 60000) {
            loggedMs = nowMs() | 1;
            logMsg("discord: interaction from someone else, ignored");
          }
          break;
        }
        lastInteractionMs = nowMs() | 1;   // the #control panel goes live (CONTROL_PANEL_LIVE_MS)
        if (data) ixEnqueue(data);   // handled in the bot task
      }
      break;
    }
    default:
      break;
  }

  cJSON_Delete(d);
}

static void onGatewayEvent(void *, esp_event_base_t, int32_t event_id, void *event_data) {
  esp_websocket_event_data_t *data = (esp_websocket_event_data_t *)event_data;
  switch (event_id) {
    case WEBSOCKET_EVENT_CONNECTED:
      logMsg("discord: gateway connected");
      break;
    case WEBSOCKET_EVENT_ERROR:
      logMsg("discord: gateway error");
      break;
    case WEBSOCKET_EVENT_DISCONNECTED:
    case WEBSOCKET_EVENT_CLOSED:
      if (ready) logMsg("discord: gateway disconnected, reconnecting");
      ready = false;
      heartbeatMs = 0;
      wsBufLen = 0;
      wsMsgDropped = false;
      break;
    case WEBSOCKET_EVENT_DATA: {
      if (!wsBuf) break;
      if (data->payload_offset == 0) {
        wsBufLen = 0;
        wsMsgDropped = false;
        if (data->op_code != 1) return; // Only handle complete text frames (op_code 1)
        if (data->payload_len >= WS_BUF_SIZE) {
          wsMsgDropped = true;
          static bool loggedDrop;
          if (!loggedDrop) {
            loggedDrop = true;
            logMsg("discord: gateway message exceeds buffer (%d B), dropped", data->payload_len);
          }
          return;
        }
      }
      if (wsMsgDropped) return;
      if (data->payload_offset + data->data_len >= WS_BUF_SIZE) {
        wsMsgDropped = true;
        return;
      }
      if (data->data_len > 0) {
        memcpy(wsBuf + data->payload_offset, data->data_ptr, data->data_len);
      }
      wsBufLen = data->payload_offset + data->data_len;
      if (wsBufLen >= data->payload_len && data->payload_len > 0) {
        wsBuf[wsBufLen] = '\0';
        handleGatewayMessage(wsBuf, wsBufLen);
        wsBufLen = 0;
      }
      break;
    }
    default:
      break;
  }
}

// The gateway client; when it can't be created (low internal RAM at boot)
// the bot loop tries again every 30 s
static void gatewayStart() {
  esp_websocket_client_config_t ws_cfg = {};
  ws_cfg.uri = "wss://gateway.discord.gg/?v=10&encoding=json";
  ws_cfg.crt_bundle_attach = esp_crt_bundle_attach;
  ws_cfg.reconnect_timeout_ms = 5000;
  ws_cfg.network_timeout_ms = 10000;
  ws_cfg.buffer_size = 4096;
  ws_cfg.enable_close_reconnect = true;
  ws_cfg.task_core_id_set = true;
  ws_cfg.task_core_id = 0;
  ws_cfg.task_stack = 8192;    // TLS reads and gateway parsing; interactions run in the bot task

  ws = esp_websocket_client_init(&ws_cfg);
  if (ws) {
    esp_websocket_register_events(ws, WEBSOCKET_EVENT_ANY, onGatewayEvent, nullptr);
    esp_err_t err = esp_websocket_client_start(ws);
    if (err != ESP_OK) {
      // no task (low RAM): drop the client so the bot loop's 30 s retry runs
      logMsg("discord: gateway start failed (%s), retrying in 30 s", esp_err_to_name(err));
      esp_websocket_client_destroy(ws);
      ws = nullptr;
    }
  } else {
    logMsg("discord: gateway client init failed (internal RAM free %u), retrying in 30 s",
           (unsigned)heap_caps_get_free_size(MALLOC_CAP_INTERNAL));
  }
}

static void botTask(void *) {
  while (!netUp()) sleepMs(500);
  registerCommands();
  gatewayStart();
  uint32_t lastGatewayTryMs = nowMs();

  PcState lastPc = pcState();
  uint32_t lastLogPostMs = 0, lastCtlSyncMs = 0;
  bool ctlSynced = false;
  for (;;) {
    if (!ws && netUp() && nowMs() - lastGatewayTryMs >= 30000) {
      lastGatewayTryMs = nowMs();
      gatewayStart();
    }
    if (requestReconnect) {
      requestReconnect = false;
      if (ws) esp_websocket_client_close(ws, pdMS_TO_TICKS(1000));
    }
    ixService();   // heartbeat, then button clicks and slash commands
    panelLaterService();
    bridgeService();
    actService();      // #act: watch-button relay   // Agent Bridge channels: notices when a message can't get through
    PcState pc = pcState();
    if (pc != lastPc && ready) {
      lastPc = pc;
      if (nightPowerQuiet()) logMsg("discord: PC state change not posted, night mode's own post covers it");
      else if (pc == PC_ON) postChannelEmbed(DC_PC, "PC is on", nullptr, 0x57F287);
      else if (pc == PC_OFF) postChannelEmbed(DC_PC, "PC is asleep or off", nullptr, 0xE67E22);
      else postChannelEmbed(DC_PC, "PC state unknown", nullptr, 0x99AAB5);
      lastCtlSyncMs = 0;   // the panel shows the PC state too
    }
    static NotifyMsg *nmsg = (NotifyMsg *)psramCalloc(sizeof(NotifyMsg));   // 600+ B: off the stack and internal RAM
    while (ready && nmsg && notifyQueue && xQueueReceive(notifyQueue, nmsg, 0) == pdTRUE) {
      DiscordChannel ch = (DiscordChannel)nmsg->ch;
      if (!nmsg->plain) {
        postChannelEmbed(ch, nmsg->text, nmsg->desc, nmsg->color, nmsg->prio);
      } else if (!strcmp(nmsg->text, "PC reset")) {
        postChannelEmbed(ch, "PC reset", nullptr, 0xED4245);
      } else if (!strncmp(nmsg->text, "door B", 6)) { // from cmdDoor: "door Bn"
        char title[32];
        snprintf(title, sizeof title, "Door button %.4s pressed", nmsg->text + 6);
        postChannelEmbed(ch, title, nullptr, 0x5865F2);
      } else {
        postChannelEmbed(ch, nmsg->text, nullptr, 0x5865F2);
      }
    }
    // #logging: every 10 s, sooner while a backlog is waiting
    if (ready && logRing && logLen &&
        nowMs() - lastLogPostMs >= (logLen > LOG_POST_MAX ? 2000u : 10000u)) {
      lastLogPostMs = nowMs();
      postLogBatch();
    }
    // #control: posted once online. For CONTROL_PANEL_LIVE_MS after someone
    // uses the bot it is brought up to date every CONTROL_PANEL_REFRESH_MS
    // (when something changed); otherwise every 10 min and on PC changes.
    // Discord caps edits to messages older than an hour, so no idle 5 s edits.
    uint32_t sinceIx = nowMs() - lastInteractionMs;
    bool live = lastInteractionMs && sinceIx < CONTROL_PANEL_LIVE_MS;
    uint32_t every = live ? CONTROL_PANEL_REFRESH_MS : 10 * 60 * 1000;
    if (ready && DISCORD_CH_CONTROL[0] && (!ctlSynced || !lastCtlSyncMs || nowMs() - lastCtlSyncMs >= every)) {
      bool force = !ctlSynced || !lastCtlSyncMs || !live;
      ctlSynced = true;
      lastCtlSyncMs = nowMs();
      controlPanelSync(force);
    }
    if (panelActive && panelToken[0] &&
        (nowMs() - panelTouchedMs >= ACTIONS_PANEL_TTL_MS || nowMs() - panelOpenedMs >= PANEL_TOKEN_LIFE_MS)) {
      deleteActivePanel();
    }
    sleepMs(20);
  }
}

void discordInit() {
  // the zone from NVS here on the main task, before logRing exists: once it
  // does, any task's log line reads the local time (sys_evt has 2.3 KB of stack)
  boardTimeInit();
  if (!DISCORD_TOKEN[0]) { logMsg("discord: off (no DISCORD_TOKEN in settings.h)"); return; }
  reqReply = (char *)psramCalloc(REQ_REPLY_MAX);
  reqDone = xSemaphoreCreateBinary();
  restMutex[0] = xSemaphoreCreateMutex();
  restMutex[1] = xSemaphoreCreateMutex();
  if (!reqReply || !reqDone || !restMutex[0] || !restMutex[1]) { logMsg("discord: off (no memory)"); return; }
  ixQueue = xQueueCreate(IX_QUEUE_DEPTH, sizeof(char *));
  notifyQueue = xQueueCreateWithCaps(NOTIFY_QUEUE_DEPTH, sizeof(NotifyMsg), MALLOC_CAP_SPIRAM);
  if (!notifyQueue) notifyQueue = xQueueCreate(NOTIFY_QUEUE_DEPTH, sizeof(NotifyMsg));
  if (bridgeOn()) bridgeQueue = xQueueCreate(8, sizeof(BridgeEv));
  if (actOn()) actQueue = xQueueCreate(4, sizeof(ActEv));
  logMsg("discord: #act relay %s", actOn() ? "on" : DISCORD_CH_ACT[0] || ACT_KEY[0] ? "off (needs both DISCORD_CH_ACT and ACT_KEY)" : "off");
  wsBuf = (char *)heap_caps_malloc(WS_BUF_SIZE, MALLOC_CAP_SPIRAM | MALLOC_CAP_8BIT);
  if (!wsBuf) wsBuf = (char *)malloc(WS_BUF_SIZE);
  if (DISCORD_CH_LOG[0]) logRing = (char *)heap_caps_malloc(LOG_RING_SIZE, MALLOC_CAP_SPIRAM);
  loadControlPanelId();
  xTaskCreatePinnedToCore(botTask, "discord", 10240, nullptr, 1, &botTaskHandle, 0);
  logMsg("discord: bot starting");
}

bool discordUp() { return ready; }
