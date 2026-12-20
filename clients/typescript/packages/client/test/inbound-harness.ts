import { type Codec, type EncodeError } from "../src/index.js";
import { type ContractType, type Handlers } from "../src/generated/index.js";
import { type Call, type DataLimits, DEFAULT_DATA_LIMITS, encodeData, type Frame } from "../src/wire/index.js";
import { Inbound, type InboundHost, type InboundOptions } from "../src/inbound.js";

export type Refuser = (frame: Frame) => EncodeError | undefined;

export interface Sent {
  readonly stream: number;
  readonly frame: Frame;
}

export function harness(
  handlers: Handlers,
  extra: Partial<InboundOptions> = {},
  codec: Codec = "cbor",
  dataLimits: DataLimits = DEFAULT_DATA_LIMITS,
  startingCredit = 1_048_575,
) {
  const sent: Sent[] = [];
  const warnings: string[] = [];
  const discards: { readonly stream: number; readonly sentBefore: number }[] = [];
  const forgotten: number[] = [];
  const state = {
    clock: 0,
    ended: false,
    refuse: undefined as Refuser | undefined,
    window: 1 << 20 as number | undefined,
  };
  const host: InboundHost = {
    codec,
    dataLimits,
    startingCredit,
    get ended() {
      return state.ended;
    },
    send(stream, frame) {
      const refused = state.refuse?.(frame);
      if (refused !== undefined) throw refused;
      sent.push({ stream, frame });
    },
    sendWindow: () => state.window,
    forget: (stream) => {
      forgotten.push(stream);
    },
    discard: (stream) => {
      discards.push({ stream, sentBefore: sent.length });
    },
    defer: (task) => queueMicrotask(task),
    now: () => state.clock,
    warn: (message) => warnings.push(message),
  };
  const options: InboundOptions = {
    methods: handlers.methods(),
    maxCalls: 100n,
    discloseInternalErrors: false,
    maxPendingNotifications: 1000,
    maxPendingNotifyBytes: 4 << 20,
    ...extra,
  };
  return { inbound: new Inbound(host, options), sent, warnings, discards, forgotten, state };
}

export function call(
  method: string,
  params: readonly ContractType[],
  args: readonly unknown[],
  extra: Partial<Call> = {},
): Call {
  return { type: "CALL", method, shape: 0n, data: encodeData({ tuple: params }, {}, args, "cbor"), ...extra };
}

export async function flush(): Promise<void> {
  for (let i = 0; i < 10; i++) await Promise.resolve();
}
