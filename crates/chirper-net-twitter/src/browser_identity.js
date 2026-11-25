// Copied unmodified from third_party/twitter/pkg/connector/castle_token_webview.go
// (browserIdentityExtractJS, pinned commit cd37b7214a7fbe2dc0f0d219c89e79bb07aa8873).
// Licence: GNU Affero General Public License v3.0 (the reference's LICENSE).
(() => {
function captureBrowserHeaders() {
  function quoteClientHint(value) {
    return '"' + String(value).replace(/\\/g, "\\\\").replace(/"/g, '\\"') + '"';
  }
  const headers = { browser_user_agent: String(navigator.userAgent || "") };
  const userAgentData = navigator.userAgentData;
  if (!userAgentData) {
    return headers;
  }
  const brands = Array.from(userAgentData.brands || []);
  if (brands.length > 0) {
    headers.browser_sec_ch_ua = brands.map(item =>
      quoteClientHint(item.brand) + ";v=" + quoteClientHint(item.version)
    ).join(", ");
  }
  if (userAgentData.platform) {
    headers.browser_sec_ch_ua_platform = quoteClientHint(userAgentData.platform);
  }
  headers.browser_sec_ch_ua_mobile = userAgentData.mobile ? "?1" : "?0";
  return headers;
}

  const result = captureBrowserHeaders();
  const chromium = Array.from(navigator.userAgentData?.brands || [])
    .find(item => item.brand === "Chromium");
  if (chromium && /^\d+$/.test(String(chromium.version))) {
    result.browser_user_agent = result.browser_user_agent.replace(/\bChrome\/\d+\.\d+\.\d+\.\d+\b/,
      "Chrome/" + chromium.version + ".0.0.0");
  }
  globalThis.__BEEP_BEEP_AUTH_RESULTS__ = result;
  return result;
})()