export interface OrderInvoice {
  currency: string;
  id: string;
  paid: boolean;
  amountCents: number;
  customerId: string;
}
