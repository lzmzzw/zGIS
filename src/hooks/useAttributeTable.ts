import {
  useCallback,
  useEffect,
  useMemo,
  useState,
  type Dispatch,
  type SetStateAction,
} from "react";
import type { GeoFeature } from "../domain/types";
import { useAttributeSearch } from "../useAttributeSearch";

export interface UseAttributeTableOptions {
  features?: GeoFeature[];
  layerId?: string;
  pageSize?: number;
  debounceMs?: number;
  resetSearchOnLayerChange?: boolean;
}

export interface AttributeTableState {
  search: string;
  setSearch: Dispatch<SetStateAction<string>>;
  setSearchImmediate: (value: string) => void;
  debouncedSearch: string;
  filtered: GeoFeature[];
  searching: boolean;
  page: number;
  effectivePage: number;
  setPage: Dispatch<SetStateAction<number>>;
  pageSize: number;
  totalPages: number;
  pagedRows: GeoFeature[];
}

export function useAttributeTable({
  features,
  layerId,
  pageSize = 100,
  debounceMs = 120,
  resetSearchOnLayerChange = false,
}: UseAttributeTableOptions): AttributeTableState {
  const [search, setSearch] = useState("");
  const [debouncedSearch, setDebouncedSearch] = useState("");
  const [page, setPage] = useState(0);

  useEffect(() => {
    const timer = setTimeout(() => setDebouncedSearch(search), debounceMs);
    return () => clearTimeout(timer);
  }, [search, debounceMs]);

  const setSearchImmediate = useCallback((value: string) => {
    setSearch(value);
    setDebouncedSearch(value);
  }, []);

  const { filtered, searching } = useAttributeSearch(features, debouncedSearch);

  const totalPages = Math.max(1, Math.ceil(filtered.length / pageSize));
  const effectivePage = searching ? page : Math.min(page, totalPages - 1);
  const pagedRows = useMemo(
    () =>
      filtered.slice(
        effectivePage * pageSize,
        (effectivePage + 1) * pageSize,
      ),
    [filtered, effectivePage, pageSize],
  );

  useEffect(() => {
    if (!searching && page !== effectivePage) {
      setPage(effectivePage);
    }
  }, [page, effectivePage, searching]);

  useEffect(() => {
    setPage(0);
  }, [layerId, search]);

  useEffect(() => {
    if (resetSearchOnLayerChange) {
      setSearch("");
    }
  }, [layerId, resetSearchOnLayerChange]);

  return {
    search,
    setSearch,
    setSearchImmediate,
    debouncedSearch,
    filtered,
    searching,
    page,
    effectivePage,
    setPage,
    pageSize,
    totalPages,
    pagedRows,
  };
}
