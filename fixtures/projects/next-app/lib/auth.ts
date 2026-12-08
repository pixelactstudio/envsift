const { JWT_SIGNING_KEY, SESSION_SECRET } = process.env;

export function signingKey(): string {
  return JWT_SIGNING_KEY ?? SESSION_SECRET ?? "";
}
