import {
  type CallContext,
  type CallSignature,
  Handlers,
  type NotifyContext,
  type NotifySignature,
  type Types,
} from "@pavia/client";

const TYPES: Types = {};

const CLIENT_CALLS = {
  "chat/confirm": {
    method: "chat/confirm",
    params: ["string"],
    returns: "bool",
    types: TYPES,
  },
} satisfies Record<string, CallSignature>;

const CLIENT_NOTIFICATIONS = {
  "chat/systemNotice": {
    method: "chat/systemNotice",
    params: ["string"],
    types: TYPES,
  },
} satisfies Record<string, NotifySignature>;

/** The client methods of service `chat`: what the server may call on this client. */
export interface ChatHandlers {
  confirm(prompt: string, context: CallContext): boolean | Promise<boolean>;
  systemNotice(text: string, context: NotifyContext): void | Promise<void>;
}

/** Registers the client methods of service `chat` with `impl`, in `handlers` or a new registry. */
export function chatHandlers(impl: ChatHandlers, handlers: Handlers = new Handlers()): Handlers {
  return handlers
    .call(CLIENT_CALLS["chat/confirm"], (args, context) => impl.confirm(args[0] as string, context))
    .notify(CLIENT_NOTIFICATIONS["chat/systemNotice"], (args, context) =>
      impl.systemNotice(args[0] as string, context),
    );
}
