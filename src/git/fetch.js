// Works in a worker. Copy the borrowed WASM bytes before yielding control.
export async function exchange(url, authorization, service, request, limit) {
  const controller = new AbortController();
  const upload = request.length && service === "git-receive-pack";
  const headers = { Authorization: authorization };
  const options = {
    credentials: "omit",
    redirect: "error",
    cache: "no-store",
    referrerPolicy: "no-referrer",
    signal: controller.signal,
    headers,
  };
  if (request.length) {
    headers["Content-Type"] = "application/x-" + service + "-request";
    options.method = "POST";
    options.body = request.slice();
  }
  const stop = () => controller.abort();
  const deadline = upload ? undefined : setTimeout(stop, 600000);
  let timer = setTimeout(stop, upload ? 3600000 : 30000);
  try {
    const response = await globalThis.fetch(url, options);
    if (response.status !== 200) throw response.status;
    const reader = response.body.getReader();
    let data = new Uint8Array(0);
    let used = 0;
    for (;;) {
      if (!upload) {
        clearTimeout(timer);
        timer = setTimeout(stop, 30000);
      }
      const { done, value } = await reader.read();
      if (done) return data.subarray(0, used);
      const size = used + value.length;
      if (size > limit) throw "limit";
      if (size > data.length) {
        const next = new Uint8Array(Math.min(limit, Math.max(size, data.length * 2)));
        next.set(data);
        data = next;
      }
      data.set(value, used);
      used = size;
    }
  } finally {
    clearTimeout(deadline);
    clearTimeout(timer);
    controller.abort();
  }
}
