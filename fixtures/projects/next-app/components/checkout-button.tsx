"use client";

const publishableKey = process.env.NEXT_PUBLIC_STRIPE_PUBLISHABLE_KEY;
const secretKey = process.env.STRIPE_SECRET_KEY;

export function CheckoutButton() {
  return (
    <button data-key={publishableKey} data-ready={Boolean(secretKey)}>
      Pay
    </button>
  );
}
