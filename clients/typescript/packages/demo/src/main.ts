import { mountDashboard } from "./dashboard.js";
import { mountGreeting } from "./greeting.js";
import { part } from "./panel.js";

void mountGreeting(part(document.body, "#greeting"));
void mountDashboard(part(document.body, "#dashboard"));
