import init, { Books } from "./browser_check.js";

self.onmessage = async ({ data: { payload } }) => {
  try {
    await init();
    await Books.create(payload.url, payload.key, payload.password);
    self.postMessage("created");
  } catch (error) {
    self.postMessage(String(error));
  } finally {
    self.close();
  }
};
