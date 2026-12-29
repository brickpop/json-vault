import init, { Books } from "./browser_check.js";

const ready = init();
let books;
let busy = false;

self.onmessage = async ({ data: { action, payload } }) => {
  if (busy) return self.postMessage("busy");
  busy = true;
  try {
    await ready;
    if (action === "open" && !books) {
      books = await Books.open(payload.url, payload.key, payload.password);
      self.postMessage("ready");
    } else if (action === "edit" && books) {
      books.edit(payload.title);
      self.postMessage("edited");
    } else if (action === "save" && books) {
      await books.save();
      self.postMessage("saved");
    } else {
      self.postMessage("invalid action");
    }
  } catch (error) {
    // A failed open has no handle. A failed save keeps the edits.
    self.postMessage(error === "offline" ? action + " offline" : String(error));
  } finally {
    busy = false;
  }
};
