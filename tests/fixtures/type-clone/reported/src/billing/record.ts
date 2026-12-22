export interface BillingRecord {
  id: string;
  customerId: string;
  amountCents: number;
  currency: string;
  paid: boolean;
}
