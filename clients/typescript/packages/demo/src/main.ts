import { mountCallback } from "./callback.js";
import { mountChat } from "./chat.js";
import { mountDashboard } from "./dashboard.js";
import { mountGreeting } from "./greeting.js";
import { part } from "./panel.js";

void mountGreeting(part(document.body, "#greeting"));
void mountDashboard(part(document.body, "#dashboard"));
void mountChat(part(document.body, "#chat"));
void mountCallback(part(document.body, "#callback"));
