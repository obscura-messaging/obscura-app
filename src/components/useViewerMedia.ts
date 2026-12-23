import { useCallback, useEffect, useMemo, useReducer, useRef, useState } from 'react';
import { AppState } from 'react-native';
import type { OnLoadData } from 'react-native-video';
import { errorMessage } from '../domain/errors';
import {
  initSlidePlayback,
  isSlideDisplayed,
  transitionSlidePlayback,
  type PauseReason,
  type SlidePlaybackEvent,
  type SlidePlaybackState,
  type ViewerGroup,
  type ViewerSlide,
} from '../domain/viewer';
import { loadAttachmentUri } from '../state/media';
import { logError } from '../utils/log';

type PlaybackAction =
  | { readonly type: 'event'; readonly event: SlidePlaybackEvent; readonly slideId?: string }
  | {
      readonly type: 'reset';
      readonly slide: ViewerSlide;
      readonly cachedUri: string | null;
      readonly pauseReasons: readonly PauseReason[];
    };

function playbackReducer(
  state: SlidePlaybackState | null,
  action: PlaybackAction,
): SlidePlaybackState | null {
  if (action.type === 'reset') {
    return initSlidePlayback(action.slide, action.cachedUri, action.pauseReasons);
  }
  if (!state) return null;
  if (action.slideId !== undefined && state.slideId !== action.slideId) return state;
  return transitionSlidePlayback(state, action.event);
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
  const [appActive, setAppActive] = useState(() => AppState.currentState === 'active');
  const [retryNonce, setRetryNonce] = useState(0);
  const [loadedVideoSlideId, setLoadedVideoSlideId] = useState<string | null>(null);
  const [playbackState, dispatchPlayback] = useReducer(playbackReducer, null);
  const mediaUris = useRef(new Map<string, string>()).current;

  const onSlideDisplayedRef = useRef(onSlideDisplayed);
  onSlideDisplayedRef.current = onSlideDisplayed;

  const pauseReasons = useMemo<readonly PauseReason[]>(() => {
    const reasons: PauseReason[] = [];
    if (!appActive) reasons.push('background');
    if (transitioning) reasons.push('transition');
    return reasons;
  }, [appActive, transitioning]);
  const pauseReasonsRef = useRef(pauseReasons);
  pauseReasonsRef.current = pauseReasons;

  // Media is downloaded and cached by the id of the entry that carries it.
  const mediaEntryId = slide?.attachment ? slide.id : undefined;
  const attMediaType = slide?.attachment?.mediaType;
  const attachment = useMemo(
    () =>
      mediaEntryId !== undefined && attMediaType !== undefined
        ? { entryId: mediaEntryId, mediaType: attMediaType }
        : null,
    [mediaEntryId, attMediaType],
  );

  const cachedUri = attachment ? (mediaUris.get(attachment.entryId) ?? null) : null;
  const playback: SlidePlaybackState | null = slide
    ? playbackState && playbackState.slideId === slide.id
      ? playbackState
      : initSlidePlayback(slide, cachedUri, pauseReasons)
    : null;

  const slideId = slide?.id;
  const slideRef = useRef(slide);
  slideRef.current = slide;

  useEffect(() => {
    setLoadedVideoSlideId(null);
    const current = slideRef.current;
    if (!current || slideId === undefined) return;
    const uri = current.attachment ? (mediaUris.get(current.id) ?? null) : null;
    dispatchPlayback({
      type: 'reset',
      slide: current,
      cachedUri: uri,
      pauseReasons: pauseReasonsRef.current,
    });
  }, [slideId, mediaUris]);

  useEffect(() => {
    const sub = AppState.addEventListener('change', nextState => {
      const active = nextState === 'active';
      setAppActive(active);
      dispatchPlayback({
        type: 'event',
        event: active
          ? { type: 'resume', reason: 'background' }
          : { type: 'pause', reason: 'background' },
      });
    });
    return () => sub.remove();
  }, []);

  const needsDownload = playback?.status === 'loading' && attachment !== null;
  const downloadEntryId = needsDownload ? attachment.entryId : undefined;

  useEffect(() => {
    if (downloadEntryId === undefined) return;
    let cancelled = false;
    (async () => {
      try {
        const uri = await loadAttachmentUri(downloadEntryId, mediaUris);
        if (!cancelled) {
          dispatchPlayback({
            type: 'event',
            slideId: downloadEntryId,
            event: { type: 'mediaLoaded', uri },
          });
        }
      } catch (e) {
        logError('storyMedia.load', e);
        if (!cancelled) {
          dispatchPlayback({
            type: 'event',
            slideId: downloadEntryId,
            event: { type: 'mediaFailed', error: errorMessage(e) },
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
      if (candidate?.attachment && !mediaUris.has(candidate.id)) {
        loadAttachmentUri(candidate.id, mediaUris).catch(e => logError('storyMedia.prefetch', e));
      }
    }
  }, [group, storyIdx, groups, groupIdx, mediaUris]);

  const isVideo = attachment?.mediaType === 'video';
  const displayed = playback !== null && isSlideDisplayed(playback);
  const videoReady = !isVideo || loadedVideoSlideId === slideId;

  const onVideoLoad = useCallback(
    (data: OnLoadData) => {
      if (slideId === undefined) return;
      setLoadedVideoSlideId(slideId);
      if (displayed) onSlideDisplayedRef.current?.(slideId);
      dispatchPlayback({
        type: 'event',
        slideId,
        event: { type: 'durationResolved', durationSeconds: data.duration },
      });
    },
    [slideId, displayed],
  );

  const onVideoError = useCallback(
    (e: unknown) => {
      logError('storyVideo', e);
      if (slideId === undefined) return;
      setLoadedVideoSlideId(prev => (prev === slideId ? null : prev));
      dispatchPlayback({
        type: 'event',
        slideId,
        event: { type: 'mediaFailed', error: 'Could not play video' },
      });
    },
    [slideId],
  );

  useEffect(() => {
    if (displayed && videoReady && slideId !== undefined) {
      onSlideDisplayedRef.current?.(slideId);
    }
  }, [displayed, videoReady, slideId]);

  const pauseTransition = useCallback(() => {
    dispatchPlayback({ type: 'event', event: { type: 'pause', reason: 'transition' } });
  }, []);

  const resumeTransition = useCallback(() => {
    dispatchPlayback({ type: 'event', event: { type: 'resume', reason: 'transition' } });
  }, []);

  const retryDownload = useCallback(() => {
    if (slideId === undefined) return;
    mediaUris.delete(slideId);
    setLoadedVideoSlideId(null);
    setRetryNonce(n => n + 1);
    dispatchPlayback({ type: 'event', slideId, event: { type: 'retry' } });
  }, [slideId, mediaUris]);

  return {
    isVideo,
    playback,
    onVideoLoad,
    onVideoError,
    pauseTransition,
    resumeTransition,
    retryDownload,
  };
}
