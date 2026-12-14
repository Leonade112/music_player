import type { TrackSummary } from "../types/protocol";
import { VirtualTrackList } from "./VirtualTrackList";

interface TrackListProps {
  tracks: TrackSummary[];
  emptyMessage?: string;
  onPlayTrack?: (track: TrackSummary, index: number) => void;
  onRemoveTrack?: (track: TrackSummary) => void;
}

export function TrackList(props: TrackListProps) {
  return <VirtualTrackList {...props} />;
}
