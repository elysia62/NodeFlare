import { derivePassword } from "../frontend/src/password.ts";

const password = process.env.MONITOR_ADMIN_PASSWORD;
if (!password) throw new Error("MONITOR_ADMIN_PASSWORD is required");
console.log(await derivePassword(password, process.argv[2], "en"));
