import { mountChat } from "./chat.js";
import { mountDashboard } from "./dashboard.js";
import { mountGreeting } from "./greeting.js";
import { part } from "./panel.js";
import { mountVisitors } from "./visitors.js";

void mountGreeting(part(document.body, "#greeting"));
void mountDashboard(part(document.body, "#dashboard"));
void mountChat(part(document.body, "#chat"));
void mountVisitors(part(document.body, "#visitors"));
