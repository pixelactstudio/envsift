import { CheckoutButton } from "../components/checkout-button";

export default function Page() {
  return (
    <main>
      <p>API: {process.env.NEXT_PUBLIC_API_URL}</p>
      <CheckoutButton />
    </main>
  );
}
