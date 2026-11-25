// Copied unmodified from third_party/twitter/pkg/connector/castle_token_webview.go (browserHeadersExtractJS) of mautrix-twitter
// (pinned commit cd37b7214a7fbe2dc0f0d219c89e79bb07aa8873, third_party/pins.txt).
// Licence: GNU Affero General Public License v3.0 (the reference's LICENSE; Copyright (C) 2025
// Tulir Asokan). The header below is the only addition.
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
