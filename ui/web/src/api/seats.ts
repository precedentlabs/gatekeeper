import type { InviteCreated, SeatInvite, SeatInviteCreate } from "@gatekeeper/shared/api";

import { useAdminGet, useAdminWrite } from "./query";

/** Asked again each minute: people join while the page is open. */
export const useSeatInvites = () => useAdminGet<SeatInvite[]>("seat-invites", 60_000);

export const useCreateSeatInvite = () =>
  useAdminWrite((api, body: SeatInviteCreate) => api.post<InviteCreated>("seat-invites", body));

export const useCloseSeatInvite = () =>
  useAdminWrite((api, id: number) => api.post<SeatInvite>(`seat-invites/${id}/close`));
