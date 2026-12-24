import { createQuery, useQueryClient } from "@tanstack/svelte-query";
import type { CreateBookmark } from "@bindings/CreateBookmark";
import type { UpdateBookmark } from "@bindings/UpdateBookmark";
import { andThen } from "./andThen";
import { endpoints } from "./endpoints";
import { qk } from "./keys";
import { hasFeature } from "#lib/features.svelte.ts";

/** Saved messages, newest first; `q` is applied server-side. */
export const useBookmarks = (q: () => string = () => "") =>
  createQuery(() => ({
    queryKey: qk.bookmarks(q()),
    queryFn: () => endpoints.bookmarks(q()),
    enabled: hasFeature("organising"),
  }));

export function useBookmarkActions() {
  const qc = useQueryClient();
  const invalidate = () => qc.invalidateQueries({ queryKey: qk.bookmarksAll });
  return {
    create: (body: CreateBookmark) =>
      andThen(endpoints.createBookmark(body), invalidate),
    update: (id: string, body: UpdateBookmark) =>
      andThen(endpoints.updateBookmark(id, body), invalidate),
    remove: (id: string) =>
      andThen(endpoints.deleteBookmark(id), invalidate),
  };
}
