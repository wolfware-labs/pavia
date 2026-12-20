import { defaultClientConditions, defaultServerConditions } from "vite";

export const clientSource = {
  resolve: { conditions: ["@pavia/source", ...defaultClientConditions] },
  ssr: { resolve: { conditions: ["@pavia/source", ...defaultServerConditions] } },
};
