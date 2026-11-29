/**
 * A first-in, first-out queue whose {@link shift} takes constant time on average: a read index
 * over an array, which drops the items already taken once they are half of it. `Array.shift`
 * moves every item left behind, so draining a long queue with it takes time quadratic in its length.
 */
export class Fifo<T> {
  private readonly items: T[] = [];
  private head = 0;

  /** How many items wait. */
  get length(): number {
    return this.items.length - this.head;
  }

  /** Adds `item` at the back. */
  push(item: T): void {
    this.items.push(item);
  }

  /** Inserts `item` with `index` items before it, `index` at most {@link length}. */
  insert(index: number, item: T): void {
    this.items.splice(this.head + index, 0, item);
  }

  /** Takes the front item, or `undefined` when none waits. */
  shift(): T | undefined {
    if (this.head === this.items.length) return undefined;
    const item = this.items[this.head] as T;
    this.head++;
    if (this.head * 2 >= this.items.length) {
      this.items.splice(0, this.head);
      this.head = 0;
    }
    return item;
  }

  /** Keeps the first `length` items and drops the rest, `length` at most {@link length}. */
  truncate(length: number): void {
    this.items.length = this.head + length;
  }
}
