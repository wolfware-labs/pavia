const ITEM_BYTES = 32 * 1024;

export async function* chunks(file: Blob): AsyncGenerator<Uint8Array> {
  const reader = file.stream().getReader();
  try {
    while (true) {
      const { done, value } = await reader.read();
      if (done) return;
      for (let offset = 0; offset < value.length; offset += ITEM_BYTES) {
        yield value.subarray(offset, offset + ITEM_BYTES);
      }
    }
  } finally {
    await reader.cancel();
  }
}
