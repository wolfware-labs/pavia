/**
 * A queue of lines that a page pushes and a call reads as an `AsyncIterable`: `push` adds a line, and the
 * reader gets it as soon as it asks, or at once when it was already waiting. `end` finishes the iteration
 * after the queued lines. It serves one reader at a time.
 */
export class Lines implements AsyncIterable<string> {
  #queued: string[] = [];
  #waiting: ((result: IteratorResult<string>) => void) | undefined;
  #ended = false;

  push(line: string): void {
    if (this.#ended) return;
    const waiting = this.#waiting;
    if (waiting === undefined) {
      this.#queued.push(line);
      return;
    }
    this.#waiting = undefined;
    waiting({ done: false, value: line });
  }

  end(): void {
    this.#ended = true;
    const waiting = this.#waiting;
    this.#waiting = undefined;
    waiting?.({ done: true, value: undefined });
  }

  [Symbol.asyncIterator](): AsyncIterator<string> {
    return {
      next: () => {
        const line = this.#queued.shift();
        if (line !== undefined) return Promise.resolve({ done: false, value: line });
        if (this.#ended) return Promise.resolve({ done: true, value: undefined });
        return new Promise((resolve) => {
          this.#waiting = resolve;
        });
      },
      return: () => {
        this.end();
        return Promise.resolve({ done: true, value: undefined });
      },
    };
  }
}
