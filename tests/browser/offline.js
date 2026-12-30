// Exercise the published worker. The first save and its one retry cannot
// reach lsond. The next save lands but loses its reply.
import "./online.js";
const real = globalThis.fetch;
let firstOpen = true;
let attempts = 0;
globalThis.fetch = async (url, options) => {
  if (firstOpen && url.endsWith("/info/refs?service=git-upload-pack")) {
    firstOpen = false;
    throw Error("offline");
  }
  if (!url.endsWith("/git-receive-pack")) return real(url, options);
  if (++attempts <= 2) throw Error("offline");
  if (attempts === 3) await (await real(url, options)).arrayBuffer();
  throw Error("reply lost");
};
