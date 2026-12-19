#include "net.h"

#include <esp_event.h>
#include <esp_heap_caps.h>
#include <esp_http_server.h>
#include <esp_netif.h>
#include <esp_system.h>
#include <esp_wifi.h>
#include <mdns.h>
#include <stdio.h>
#include <string.h>

#include "bench.h"
#include "config.h"
#include "layout.h"
#include "log.h"
#include "settings_or_example.h"
#include "sys.h"

static bool httpStarted;
static char ip[16];
// Watchdogs for a link that stops coming back on its own (netPoll)
static const uint32_t NET_SILENT_MS = 5 * 60 * 1000;    // up but no answers: rejoin
static const uint32_t NET_STUCK_MS = 60 * 1000;         // down and no driver events: connect again
static const uint32_t NET_RESTART_MS = 10 * 60 * 1000;  // down this long: restart the Wi-Fi driver
static volatile uint32_t lastTrafficMs, lastWifiEventMs, downSinceMs;
static httpd_handle_t httpServer;

static bool constantTimeEq(const char *a, const char *b) {
  size_t la = strlen(a);
  size_t lb = strlen(b);
  volatile unsigned char diff = (unsigned char)(la ^ lb);
  size_t maxLen = la > lb ? la : lb;
  for (size_t i = 0; i < maxLen; i++) {
    unsigned char ca = (i < la) ? (unsigned char)a[i] : 0;
    unsigned char cb = (i < lb) ? (unsigned char)b[i] : 0;
    diff |= (unsigned char)(ca ^ cb);
  }
  return diff == 0;
}

static esp_err_t rootGetHandler(httpd_req_t *req) {
  char buf[96];
  snprintf(buf, sizeof buf, "ESP32 PC Control online (%s, uptime %lu s)\n",
           netIp(), (unsigned long)(nowMs() / 1000));
  httpd_resp_set_type(req, "text/plain");
  return httpd_resp_send(req, buf, HTTPD_RESP_USE_STRLEN);
}

// An upload that sends nothing this long is dropped: httpd_req_recv times
// out every few seconds and the loops below retry, and a client that stalls
// without closing would otherwise hold the HTTP task
constexpr uint32_t UPLOAD_STALL_MS = 30000;

// X-OTA-Pass on every route but `/`. Five wrong ones lock the server for 30 s
// (guessing is limited to that pace; the HTTP task handles one request at a
// time, so these need no lock). False: the 403 or 429 is already sent.
static bool passOk(httpd_req_t *req) {
  static uint8_t fails;
  static uint32_t lockedUntilMs;
  if (lockedUntilMs && (int32_t)(lockedUntilMs - nowMs()) > 0) {
    httpd_resp_set_status(req, "429 Too Many Requests");
    httpd_resp_send(req, "Too many wrong passwords, wait 30 s", HTTPD_RESP_USE_STRLEN);
    return false;
  }
  char passHdr[64] = {0};
  if (httpd_req_get_hdr_value_str(req, "X-OTA-Pass", passHdr, sizeof passHdr) == ESP_OK && constantTimeEq(passHdr, OTA_PASS)) {
    fails = 0;
    return true;
  }
  if (++fails >= 5) {
    fails = 0;
    lockedUntilMs = (nowMs() + 30000) | 1;
    logMsg("http: 5 wrong passwords, locked for 30 s");
  }
  httpd_resp_send_err(req, HTTPD_403_FORBIDDEN, "Forbidden");
  return false;
}

static esp_err_t benchGetHandler(httpd_req_t *req) {
  if (!passOk(req)) return ESP_OK;
  return benchHttpHandler(req);
}

// Upload half of the Wi-Fi test (scripts/wifi_speed.py; GET /bench is the
// download half): reads the body, drops it, answers "<bytes> B in <ms> ms".
static esp_err_t benchPostHandler(httpd_req_t *req) {
  if (!passOk(req)) return ESP_OK;
  static char buf[4096];
  int remaining = req->content_len, total = 0;
  uint32_t t0 = nowMs(), lastDataMs = t0;
  while (remaining > 0) {
    int r = httpd_req_recv(req, buf, remaining < (int)sizeof buf ? remaining : (int)sizeof buf);
    if (r <= 0) {
      if (r == HTTPD_SOCK_ERR_TIMEOUT && nowMs() - lastDataMs < UPLOAD_STALL_MS) continue;
      return ESP_FAIL;
    }
    lastDataMs = nowMs();
    total += r;
    remaining -= r;
  }
  uint32_t ms = nowMs() - t0;
  char out[64];
  snprintf(out, sizeof out, "%d B in %lu ms\n", total, (unsigned long)ms);
  logMsg("bench wifi: got %d KB in %lu ms (%.1f Mbit/s)", total / 1024, (unsigned long)ms, ms ? total * 0.008 / ms : 0.0);
  httpd_resp_set_type(req, "text/plain");
  return httpd_resp_send(req, out, HTTPD_RESP_USE_STRLEN);
}

static esp_err_t layoutPutHandler(httpd_req_t *req) {
  if (!passOk(req)) return ESP_OK;

  if (req->content_len <= 0) {
    httpd_resp_send_err(req, HTTPD_400_BAD_REQUEST, "Content-Length required");
    return ESP_OK;
  }

  if (req->content_len > 16384) {
    httpd_resp_send_err(req, HTTPD_400_BAD_REQUEST, "Payload too large (>16KB)");
    return ESP_OK;
  }

  char *buf = (char *)heap_caps_malloc(req->content_len + 1, MALLOC_CAP_SPIRAM | MALLOC_CAP_8BIT);
  if (!buf) buf = (char *)malloc(req->content_len + 1);
  if (!buf) {
    httpd_resp_send_err(req, HTTPD_500_INTERNAL_SERVER_ERROR, "Out of memory");
    return ESP_OK;
  }

  int remaining = req->content_len;
  int receivedTotal = 0;
  uint32_t lastDataMs = nowMs();
  while (remaining > 0) {
    int received = httpd_req_recv(req, buf + receivedTotal, remaining);
    if (received <= 0) {
      if (received == HTTPD_SOCK_ERR_TIMEOUT && nowMs() - lastDataMs < UPLOAD_STALL_MS) continue;
      free(buf);
      httpd_resp_send_err(req, HTTPD_500_INTERNAL_SERVER_ERROR, "Receive failed");
      return ESP_FAIL;
    }
    lastDataMs = nowMs();
    receivedTotal += received;
    remaining -= received;
  }
  buf[receivedTotal] = '\0';

  const char *err = layoutApply(buf, (size_t)receivedTotal);
  free(buf);

  if (err) {
    httpd_resp_send_err(req, HTTPD_400_BAD_REQUEST, err);
    return ESP_OK;
  }

  httpd_resp_send(req, "OK", HTTPD_RESP_USE_STRLEN);
  return ESP_OK;
}

static volatile bool scanning;   // `wifi scan` holds the reconnect off
static bool wifiStarted;         // netInit got as far as connecting

static void wifiEventHandler(void *, esp_event_base_t event_base, int32_t event_id, void *event_data) {
  if (event_base == WIFI_EVENT && event_id == WIFI_EVENT_STA_DISCONNECTED) {
    wifi_event_sta_disconnected_t *disconn = (wifi_event_sta_disconnected_t *)event_data;
    // a join that keeps failing says why: when the reason changes, else once a minute
    static uint8_t lastReason;
    static uint32_t lastReasonMs;
    uint8_t reason = disconn->reason;
    if (ip[0]) {
      logMsg("wifi: disconnected (reason %u), retrying", reason);
    } else if (reason != lastReason || nowMs() - lastReasonMs >= 60000) {
      const char *why = reason == WIFI_REASON_NO_AP_FOUND ? ", network not seen"
                      : reason == WIFI_REASON_AUTH_FAIL || reason == WIFI_REASON_4WAY_HANDSHAKE_TIMEOUT ||
                        reason == WIFI_REASON_HANDSHAKE_TIMEOUT ? ", wrong password or security mode"
                      : reason == WIFI_REASON_NO_AP_FOUND_W_COMPATIBLE_SECURITY ? ", security mode not supported"
                      : reason == WIFI_REASON_ASSOC_FAIL || reason == WIFI_REASON_ASSOC_EXPIRE ? ", router refused" : "";
      logMsg("wifi: can't join %s (reason %u%s), retrying", WIFI_SSID, reason, why);
      lastReasonMs = nowMs();
    }
    lastReason = reason;
    if (ip[0]) downSinceMs = nowMs();
    ip[0] = 0;
    lastWifiEventMs = nowMs();
    if (!scanning) esp_wifi_connect();
  } else if (event_base == IP_EVENT && event_id == IP_EVENT_STA_LOST_IP) {
    // the address went away without a disconnect (DHCP lease lost): rejoin
    logMsg("wifi: lost the IP address, rejoining");
    ip[0] = 0;
    downSinceMs = nowMs();
    lastWifiEventMs = downSinceMs;
    esp_wifi_disconnect();   // the disconnect event connects again
  } else if (event_base == IP_EVENT && event_id == IP_EVENT_STA_GOT_IP) {
    ip_event_got_ip_t *event = (ip_event_got_ip_t *)event_data;
    lastTrafficMs = nowMs();
    lastWifiEventMs = lastTrafficMs;
    snprintf(ip, sizeof ip, IPSTR, IP2STR(&event->ip_info.ip));
    logMsg("wifi: connected to %s, %s, %d dBm", WIFI_SSID, ip, netRssi());
  }
}

void netInit() {
  if (!strcmp(WIFI_SSID, "your-wifi") || !strcmp(WIFI_PASS, "your-wifi-password")) {
    logMsg("wifi: off -- fill in WIFI_SSID / WIFI_PASS in settings.h");
    return;
  }

  esp_netif_init();
  esp_netif_t *sta_netif = esp_netif_create_default_wifi_sta();
  esp_netif_set_hostname(sta_netif, NET_HOSTNAME);

  wifi_init_config_t cfg = WIFI_INIT_CONFIG_DEFAULT();
  esp_err_t e = esp_wifi_init(&cfg);
  if (e != ESP_OK) logMsg("wifi: init failed (%s)", esp_err_to_name(e));

  esp_event_handler_instance_register(WIFI_EVENT, ESP_EVENT_ANY_ID, &wifiEventHandler, nullptr, nullptr);
  esp_event_handler_instance_register(IP_EVENT, IP_EVENT_STA_GOT_IP, &wifiEventHandler, nullptr, nullptr);
  esp_event_handler_instance_register(IP_EVENT, IP_EVENT_STA_LOST_IP, &wifiEventHandler, nullptr, nullptr);

  esp_wifi_set_mode(WIFI_MODE_STA);

  wifi_config_t wifi_cfg = {};
  strncpy((char *)wifi_cfg.sta.ssid, WIFI_SSID, sizeof(wifi_cfg.sta.ssid));
  strncpy((char *)wifi_cfg.sta.password, WIFI_PASS, sizeof(wifi_cfg.sta.password));
  // Two APs share the SSID (ch 9 next to the board, ch 4 farther off). The
  // default fast scan joins the first match, lowest channel first: the far
  // one, with 300-600 ms ping spikes and gateway stalls (2026-12-07). Scan
  // every channel and take the strongest.
  wifi_cfg.sta.scan_method = WIFI_ALL_CHANNEL_SCAN;
  wifi_cfg.sta.sort_method = WIFI_CONNECT_AP_BY_SIGNAL;
  esp_wifi_set_config(WIFI_IF_STA, &wifi_cfg);

  e = esp_wifi_start();
  if (e != ESP_OK) logMsg("wifi: start failed (%s)", esp_err_to_name(e));
  esp_wifi_set_ps(NET_WIFI_PS);
  // the router is close: a lower TX power cap trims the current peaks on
  // the 5 V the board shares with the PC (units of 0.25 dBm)
  esp_wifi_set_max_tx_power((int8_t)(NET_WIFI_TX_DBM * 4));
  e = esp_wifi_connect();
  if (e != ESP_OK) logMsg("wifi: connect failed (%s)", esp_err_to_name(e));
  downSinceMs = nowMs();
  lastWifiEventMs = downSinceMs;
  wifiStarted = true;
  logMsg("wifi: joining %s", WIFI_SSID);
}

void netNoteTraffic() { lastTrafficMs = nowMs(); }

// Recovery the driver's own retries don't cover: no events at all while
// down, a driver that stays down for many minutes, and an association that
// is up but passes nothing (router hung, lease gone quietly)
static void netWatchdog() {
  if (!wifiStarted || scanning) return;
  uint32_t now = nowMs();
  // signed: the other tasks stamp these, maybe just after now was read
  if (!netUp()) {
    if ((int32_t)(now - downSinceMs) >= (int32_t)NET_RESTART_MS) {
      logMsg("wifi: down for %u min, restarting the Wi-Fi driver", (unsigned)((now - downSinceMs) / 60000));
      esp_wifi_stop();
      esp_wifi_start();
      esp_wifi_set_ps(NET_WIFI_PS);
      esp_wifi_set_max_tx_power((int8_t)(NET_WIFI_TX_DBM * 4));
      esp_wifi_connect();
      downSinceMs = now;
      lastWifiEventMs = now;
    } else if ((int32_t)(now - lastWifiEventMs) >= (int32_t)NET_STUCK_MS) {
      lastWifiEventMs = now;
      esp_wifi_connect();
    }
    return;
  }
  if ((int32_t)(now - lastTrafficMs) >= (int32_t)NET_SILENT_MS) {
    logMsg("wifi: no answers from the network for %u min, rejoining", (unsigned)((now - lastTrafficMs) / 60000));
    lastTrafficMs = now;
    esp_wifi_disconnect();   // the disconnect event connects again
  }
}

// `wifi scan`: drops the connection attempt, lists every network the board
// hears (hidden ones too), then joins again. Blocks the caller ~3 s.
void netInfo() {
  wifi_ap_record_t ap = {};
  int8_t tx = 0;
  esp_wifi_get_max_tx_power(&tx);
  if (esp_wifi_sta_get_ap_info(&ap) != ESP_OK) {
    logMsg("wifi: not associated | tx cap %.1f dBm", tx / 4.0);
    return;
  }
  const char *phy = ap.phy_11ax ? "11ax" : ap.phy_11n ? "11n" : ap.phy_11g ? "11g" : "11b";
  logMsg("wifi: %s ch %u rssi %d dBm %s | tx cap %.1f dBm | %s", (const char *)ap.ssid, ap.primary, ap.rssi, phy,
         tx / 4.0, netUp() ? netIp() : "no IP");
}

void netSetTx(int dbm) {
  if (dbm < 2 || dbm > 20) {
    logMsg("wifi: tx usage wifi tx <2-20>");
    return;
  }
  esp_err_t e = esp_wifi_set_max_tx_power((int8_t)(dbm * 4));
  int8_t tx = 0;
  esp_wifi_get_max_tx_power(&tx);
  logMsg("wifi: tx cap %s, now %.1f dBm (until restart)", e == ESP_OK ? "set" : esp_err_to_name(e), tx / 4.0);
}

void netScan() {
  scanning = true;
  esp_wifi_disconnect();
  vTaskDelay(pdMS_TO_TICKS(200));
  wifi_scan_config_t sc = {};
  sc.show_hidden = true;
  esp_err_t e = esp_wifi_scan_start(&sc, true);
  if (e != ESP_OK) {
    logMsg("wifi: scan failed (%s)", esp_err_to_name(e));
  } else {
    uint16_t n = 0;
    esp_wifi_scan_get_ap_num(&n);
    uint16_t got = n > 30 ? 30 : n;
    wifi_ap_record_t *aps = (wifi_ap_record_t *)heap_caps_calloc(got ? got : 1, sizeof(wifi_ap_record_t), MALLOC_CAP_SPIRAM);
    if (aps && esp_wifi_scan_get_ap_records(&got, aps) == ESP_OK) {
      logMsg("wifi: %u networks heard (strongest first)", n);
      for (int i = 0; i < got; i++)
        logMsg("  %-32.32s ch %2u %4d dBm auth %d", aps[i].ssid[0] ? (const char *)aps[i].ssid : "(hidden)",
               aps[i].primary, aps[i].rssi, (int)aps[i].authmode);
    } else {
      esp_wifi_clear_ap_list();
    }
    free(aps);
  }
  wifi_country_t c;
  if (esp_wifi_get_country(&c) == ESP_OK)
    logMsg("wifi: country %.2s, channels %u-%u", c.cc, c.schan, c.schan + c.nchan - 1);
  scanning = false;
  esp_wifi_connect();
}

static volatile int rssiCached;

void netPoll() {
  netWatchdog();
  // RSSI read here, on the main loop, every 5 s, and cached for the other
  // tasks (the Discord panel). "failed to get wifi thread sem" from the driver
  // means it could not allocate the per-thread semaphore: internal RAM ran out
  static uint32_t lastRssiMs;
  if (netUp() && nowMs() - lastRssiMs >= 5000) {
    lastRssiMs = nowMs();
    wifi_ap_record_t ap;
    if (esp_wifi_sta_get_ap_info(&ap) == ESP_OK) rssiCached = ap.rssi;
  }
  if (!netUp()) return;
  if (!httpStarted) {
    httpStarted = true;
    mdns_init();
    mdns_hostname_set(NET_HOSTNAME);
    mdns_service_add(nullptr, "_http", "_tcp", 80, nullptr, 0);

    if (!OTA_PASS[0]) {
      logMsg("http: off (no OTA_PASS)");
      return;
    }

    httpd_config_t config = HTTPD_DEFAULT_CONFIG();
    config.stack_size = 6144;
    config.lru_purge_enable = true;
    config.max_open_sockets = 3;   // layout uploads, one at a time: leave sockets for TLS clients
    if (httpd_start(&httpServer, &config) == ESP_OK) {
      httpd_uri_t get_root = {
        .uri = "/",
        .method = HTTP_GET,
        .handler = rootGetHandler,
        .user_ctx = nullptr
      };
      httpd_register_uri_handler(httpServer, &get_root);

      httpd_uri_t put_layout = {
        .uri = "/layout",
        .method = HTTP_PUT,
        .handler = layoutPutHandler,
        .user_ctx = nullptr
      };
      httpd_register_uri_handler(httpServer, &put_layout);

      httpd_uri_t get_bench = {
        .uri = "/bench",
        .method = HTTP_GET,
        .handler = benchGetHandler,
        .user_ctx = nullptr
      };
      httpd_register_uri_handler(httpServer, &get_bench);

      httpd_uri_t post_bench = {.uri = "/bench", .method = HTTP_POST, .handler = benchPostHandler, .user_ctx = nullptr};
      httpd_register_uri_handler(httpServer, &post_bench);

      logMsg("http: ready at %s.local / %s", NET_HOSTNAME, ip);
    }
  }
}

bool netUp() { return ip[0] != 0; }
const char *netIp() { return ip; }

int netRssi() {
  return netUp() ? rssiCached : 0;
}
