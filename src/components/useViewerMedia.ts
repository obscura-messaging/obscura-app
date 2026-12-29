import { useCallback, useEffect, useReducer, useRef, useState } from 'react';
import type { OnLoadData } from 'react-native-video';
import {
  initSlideMedia,
  playbackStatus,
  transitionSlideMedia,
  type SlideMediaEvent,
  type SlideMediaState,
  type ViewerGroup,
  type ViewerSlide,
} from '../domain/viewer';
import { useAppActive } from '../state/appState';
import { loadAttachmentUri } from '../state/media';
import { logError } from '../utils/log';

type MediaAction =
  | { readonly type: 'event'; readonly slideId: string; readonly event: SlideMediaEvent }
  | { readonly type: 'reset'; readonly slide: ViewerSlide; readonly cachedUri: string | null };

function mediaReducer(state: SlideMediaState | null, action: MediaAction): SlideMediaState | null {
  if (action.type === 'reset') return initSlideMedia(action.slide, action.cachedUri);
  if (state?.slideId !== action.slideId) return state;
  return transitionSlideMedia(state, action.event);
}

export interface UseViewerMediaOptions {
  slide: ViewerSlide | undefined;
  group: ViewerGroup<ViewerSlide> | undefined;
  storyIdx: number;
  groups: readonly ViewerGroup<ViewerSlide>[];
  groupIdx: number;
  transitioning: boolean;
  onSlideDisplayed?: (slideId: string) => void;
}

export function useViewerMedia({
  slide,
  group,
  storyIdx,
  groups,
  groupIdx,
  transitioning,
  onSlideDisplayed,
}: UseViewerMediaOptions) {
  const appActive = useAppActive();
  const [retryNonce, setRetryNonce] = useState(0);
  const [mediaState, dispatchMedia] = useReducer(mediaReducer, null);
  const mediaUris = useRef(new Map<string, string>()).current;

  const onSlideDisplayedRef = useRef(onSlideDisplayed);
  onSlideDisplayedRef.current = onSlideDisplayed;

  // Media is downloaded and cached by the id of the entry that carries it.
  const mediaEntryId = slide?.mediaType ? slide.id : undefined;
  const cachedUri = mediaEntryId !== undefined ? (mediaUris.get(mediaEntryId) ?? null) : null;
  const media = slide
    ? mediaState?.slideId === slide.id
      ? mediaState
      : initSlideMedia(slide, cachedUri)
    : null;
  // Derived on every render, so the first render of a slide already knows what pauses it.
  const status = media && playbackStatus(media, transitioning || !appActive);

  const slideId = slide?.id;
  const slideRef = useRef(slide);
  slideRef.current = slide;

  useEffect(() => {
    const current = slideRef.current;
    if (!current || slideId === undefined) return;
    const uri = current.mediaType ? (mediaUris.get(current.id) ?? null) : null;
    dispatchMedia({ type: 'reset', slide: current, cachedUri: uri });
  }, [slideId, mediaUris]);

  const needsDownload = media?.status === 'loading' && media.mediaUri === null;
  const downloadEntryId = needsDownload ? mediaEntryId : undefined;

  useEffect(() => {
    if (downloadEntryId === undefined) return;
    let cancelled = false;
    (async () => {
      try {
        const uri = await loadAttachmentUri(downloadEntryId, mediaUris);
        if (!cancelled) {
          dispatchMedia({
            type: 'event',
            slideId: downloadEntryId,
            event: { type: 'mediaLoaded', uri },
          });
        }
      } catch (e) {
        logError('storyMedia.load', e);
        if (!cancelled) {
          dispatchMedia({
            type: 'event',
            slideId: downloadEntryId,
            event: { type: 'mediaFailed' },
          });
        }
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [downloadEntryId, retryNonce, mediaUris]);

  useEffect(() => {
    if (groupIdx < 0) return;
    const candidates = [
      group?.stories[storyIdx + 1],
      groups[groupIdx + 1]?.stories[0],
      groups[groupIdx - 1]?.stories[0],
    ];
    for (const candidate of candidates) {
      if (candidate?.mediaType && !mediaUris.has(candidate.id)) {
        loadAttachmentUri(candidate.id, mediaUris).catch(e => logError('storyMedia.prefetch', e));
      }
    }
  }, [group, storyIdx, groups, groupIdx, mediaUris]);

  const isVideo = slide?.mediaType === 'video';
  const displayed = status === 'playing';

  const onVideoLoad = useCallback(
    (data: OnLoadData) => {
      if (slideId === undefined) return;
      dispatchMedia({
        type: 'event',
        slideId,
        event: { type: 'videoLoaded', durationSeconds: data.duration },
      });
    },
    [slideId],
  );

  const onVideoError = useCallback(
    (e: unknown) => {
      logError('storyVideo', e);
      if (slideId === undefined) return;
      dispatchMedia({
        type: 'event',
        slideId,
        event: { type: 'mediaFailed' },
      });
    },
    [slideId],
  );

  useEffect(() => {
    if (displayed && slideId !== undefined) {
      onSlideDisplayedRef.current?.(slideId);
    }
  }, [displayed, slideId]);

  const retryDownload = useCallback(() => {
    if (slideId === undefined) return;
    mediaUris.delete(slideId);
    setRetryNonce(n => n + 1);
    dispatchMedia({ type: 'event', slideId, event: { type: 'retry' } });
  }, [slideId, mediaUris]);

  return {
    isVideo,
    media,
    status,
    onVideoLoad,
    onVideoError,
    retryDownload,
  };
}
