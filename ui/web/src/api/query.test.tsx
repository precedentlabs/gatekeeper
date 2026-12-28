// @vitest-environment jsdom
import { golden } from "@gatekeeper/shared/fixtures";
import { QueryClientProvider, onlineManager } from "@tanstack/react-query";
import { act, cleanup, renderHook, waitFor } from "@testing-library/react";
import type { ReactNode } from "react";
import { afterEach, expect, test, vi } from "vitest";

import { api } from "./client";
import { queryClient } from "./query";
import { useCreateInvite, useDeleteUser, useUsers } from "./users";

const wrapper = ({ children }: { children: ReactNode }) => (
  <QueryClientProvider client={queryClient}>{children}</QueryClientProvider>
);

afterEach(() => {
  cleanup();
  onlineManager.setOnline(true);
  queryClient.clear();
  vi.unstubAllGlobals();
});

test.each([true, false])(
  "reads and writes go out at once and a write refreshes what is on screen, online: %s",
  async (online) => {
    let users = [{ id: 3 }];
    vi.stubGlobal("fetch", async (_: string, init: RequestInit) => {
      if (init.method !== "DELETE") return Response.json(users);
      users = [];
      return new Response(null, { status: 204 });
    });
    onlineManager.setOnline(online);
    const { result } = renderHook(() => ({ users: useUsers(), remove: useDeleteUser() }), {
      wrapper,
    });
    await waitFor(() => expect(result.current.users.data).toEqual([{ id: 3 }]));
    act(() => result.current.remove.mutate(3));
    await waitFor(() => expect(result.current.users.data).toEqual([]));
  },
);

test("what a write carried leaves memory with the component that sent it", async () => {
  vi.stubGlobal("fetch", async () => Response.json(golden.invite_created));
  const { result, unmount } = renderHook(() => useCreateInvite(2), { wrapper });
  await act(() => result.current.mutateAsync({ is_admin: false }));
  unmount();
  await waitFor(() => expect(queryClient.getMutationCache().getAll()).toEqual([]));
});

test.each([
  [404, 1],
  [500, 3],
  [503, 1],
])("a read answered with %d is sent %d times", async (status, times) => {
  const fetch = vi.fn(async () => new Response(null, { status }));
  vi.stubGlobal("fetch", fetch);
  const read = queryClient.fetchQuery({
    queryKey: ["me"],
    queryFn: () => api.get("me"),
    retryDelay: 0,
  });
  await expect(read).rejects.toMatchObject({ status });
  expect(fetch).toHaveBeenCalledTimes(times);
});
