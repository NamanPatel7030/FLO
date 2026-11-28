import { redeemHandoff, touchAppUsage } from "@/lib/db";
import { clientIp, rateLimit } from "@/lib/ratelimit";
import { issueAppToken } from "@/lib/tokens";

export const runtime = "nodejs";

/**
 * Desktop app: one-time handoff code → {token, user}. {code, state?, verifier}: the verifier is the
 * one the app made when it started this sign-in (PKCE S256, lib/handoff-logic.ts); a code issued with
 * a challenge is useless without it. Apps from before that (0.1.11 and older) send none and can only
 * redeem codes that were issued without a challenge. Each code is spent by its first attempt.
 */
export async function POST(req: Request) {
  if (!rateLimit(`exchange:${clientIp(req)}`, 30)) return Response.json({ error: "Too many attempts." }, { status: 429 });
  const body = (await req.json().catch(() => ({}))) as { code?: unknown; state?: unknown; verifier?: unknown };
  if (typeof body.code !== "string" || !body.code.trim() || body.code.length > 200) return Response.json({ error: "Missing code." }, { status: 400 });
  const user = await redeemHandoff(body.code.trim(), typeof body.state === "string" && body.state ? body.state.slice(0, 200) : undefined, body.verifier);
  if (!user) return Response.json({ error: "That code is invalid, used or expired. Start sign-in again from Flo." }, { status: 401 });
  await touchAppUsage(user.id);
  return Response.json({ token: await issueAppToken(user), user });
}
