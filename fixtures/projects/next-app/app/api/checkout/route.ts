import Stripe from "stripe";

const stripe = new Stripe(process.env.STRIPE_SECRET_KEY ?? "");

export async function POST() {
  const session = await stripe.checkout.sessions.create({ mode: "payment" });
  return Response.json({ id: session.id });
}
