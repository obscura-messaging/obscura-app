import React, { useState, useEffect, useRef, useMemo, useCallback, useLayoutEffect } from 'react';
import {
  View,
  Text,
  TouchableOpacity,
  FlatList,
  KeyboardAvoidingView,
  Platform,
  PanResponder,
  StyleSheet,
  type ListViewToken,
} from 'react-native';
import { SafeAreaView } from 'react-native-safe-area-context';
import { useNavigation, useIsFocused } from '@react-navigation/native';
import { useHeaderHeight } from '@react-navigation/elements';
import type { NativeStackNavigationProp } from '@react-navigation/native-stack';
import {
  chatTimeline,
  conversationItems,
  pixStatus,
  unseenVisibleMessageIds,
  type ChatTimelineItem,
} from '../domain/chats';
import { useSignedIn, useMessages, useAcceptedFriends } from '../state/store';
import { markSeen, usePeerTyping, notifyTyping, sendChatMessage } from '../state/chat';
import { acknowledgeIdentityChange } from '../state/verification';
import { identityChangeNotice } from '../domain/verification';
import { useAppActive } from '../state/appState';
import { isBackSwipeGesture, shouldCompleteBackSwipe } from '../utils/gesture';
import { logError, reportError } from '../utils/log';
import { toast } from '../components/Toast';
import { PersonIcon } from '../components/icons';
import { ChatMessageRow, TypingIndicatorRow } from '../components/ChatMessageRow';
import { ChatComposer } from '../components/ChatComposer';
import type { RootStackScreenProps, RootStackParamList } from '../navigation/types';
import { openPixViewer } from '../navigation/openPixViewer';
import { useTheme } from '../theme';

function FriendButton({ onPress }: { onPress: () => void }) {
  const { colors } = useTheme();
  return (
    <TouchableOpacity style={cs.headerBtn} onPress={onPress} accessibilityLabel="Friend details">
      <PersonIcon color={colors.accent} />
    </TouchableOpacity>
  );
}

/** Built at module level so the header renders one stable component type. */
function friendButton(onPress: () => void) {
  return () => <FriendButton onPress={onPress} />;
}

const VIEWABILITY = { itemVisiblePercentThreshold: 50 };

export function ChatScreen({ route }: RootStackScreenProps<'Chat'>) {
  const { colors } = useTheme();
  const nav = useNavigation<NativeStackNavigationProp<RootStackParamList>>();
  const {
    me: { userId: myUserId },
  } = useSignedIn();
  const friends = useAcceptedFriends();
  const listed = friends.find(f => f.userId === route.params.userId);
  const friend = listed ?? { userId: route.params.userId, username: route.params.username };
  const identityNotice = listed ? identityChangeNotice(listed) : null;

  const openSafetyNumber = useCallback(
    () => nav.navigate('SafetyNumber', { userId: friend.userId, username: friend.username }),
    [nav, friend.userId, friend.username],
  );
  const openFriend = useCallback(
    () => nav.navigate('Friend', { userId: friend.userId, username: friend.username }),
    [nav, friend.userId, friend.username],
  );
  useLayoutEffect(() => {
    nav.setOptions({ headerRight: friendButton(openFriend) });
  }, [nav, openFriend]);

  const acknowledge = () =>
    acknowledgeIdentityChange(friend.userId).catch(e =>
      toast.error(reportError('identity.acknowledge', e)),
    );
  const headerHeight = useHeaderHeight();
  const allItems = useMessages();
  const listRef = useRef<FlatList<ChatTimelineItem>>(null);
  const prevCountRef = useRef(0);
  const peerTyping = usePeerTyping(friend.userId);

  const peerItems = useMemo(
    () => conversationItems(allItems, friend.userId),
    [allItems, friend.userId],
  );
  const messages = useMemo(() => peerItems.filter(item => item.kind === 'message'), [peerItems]);
  const unopenedPix = useMemo(
    () => peerItems.filter(p => p.kind === 'pix' && pixStatus(p, myUserId) === 'received_new'),
    [peerItems, myUserId],
  );
  const timeline = useMemo(
    () => chatTimeline(allItems, friend.userId, myUserId),
    [allItems, friend.userId, myUserId],
  );
  // Inverted FlatList renders index 0 at the visual bottom (above the composer), so newest is first.
  const invertedTimeline = useMemo(() => [...timeline].reverse(), [timeline]);

  useEffect(() => {
    if (timeline.length > prevCountRef.current && prevCountRef.current > 0) {
      listRef.current?.scrollToOffset({ offset: 0, animated: true });
    }
    prevCountRef.current = timeline.length;
  }, [timeline.length]);

  // Android native-stack fragments do not support interactive swipe-back; handle right-swipes directly.
  const backSwipe = useRef(
    PanResponder.create({
      onStartShouldSetPanResponder: () => false,
      onMoveShouldSetPanResponderCapture: (_e, gs) =>
        Platform.OS === 'android' && isBackSwipeGesture(gs.dx, gs.dy),
      onPanResponderRelease: (_e, gs) => {
        if (shouldCompleteBackSwipe(gs.dx, gs.vx)) nav.goBack();
      },
    }),
  ).current;

  // A received message is seen once it is on screen in the focused chat with the app foregrounded.
  const isFocused = useIsFocused();
  const appActive = useAppActive();
  const [visibleIds, setVisibleIds] = useState<ReadonlySet<string>>(new Set());
  const onViewableItemsChanged = useRef(({ viewableItems }: { viewableItems: ListViewToken[] }) => {
    setVisibleIds(new Set(viewableItems.map(v => (v.item as ChatTimelineItem).id)));
  }).current;
  const marked = useRef(new Set<string>());
  useEffect(() => {
    if (!isFocused || !appActive) return;
    for (const id of unseenVisibleMessageIds(messages, visibleIds, myUserId, marked.current)) {
      marked.current.add(id);
      markSeen(id).catch(e => {
        marked.current.delete(id);
        logError('seen.message:' + id, e);
      });
    }
  }, [isFocused, appActive, visibleIds, messages, myUserId]);

  const handleSend = useCallback(
    (content: string) => sendChatMessage(friend.userId, content),
    [friend.userId],
  );
  const handleTypingChange = useCallback(
    (prevText: string, nextText: string) => notifyTyping(friend.userId, prevText, nextText),
    [friend.userId],
  );
  const handleOpenPix = () => openPixViewer(nav, friend, unopenedPix);

  return (
    <SafeAreaView
      style={[cs.container, { backgroundColor: colors.bg }]}
      edges={['bottom']}
      {...backSwipe.panHandlers}
    >
      <KeyboardAvoidingView
        style={[cs.container, { backgroundColor: colors.bg }]}
        behavior={Platform.OS === 'ios' ? 'padding' : 'height'}
        keyboardVerticalOffset={headerHeight}
      >
        {identityNotice !== null && (
          <View
            style={[
              cs.notice,
              { backgroundColor: colors.surface, borderBottomColor: colors.border },
            ]}
          >
            <Text style={[cs.noticeText, { color: colors.text }]}>{identityNotice}</Text>
            <TouchableOpacity onPress={openSafetyNumber}>
              <Text style={[cs.noticeAction, { color: colors.accent }]}>View</Text>
            </TouchableOpacity>
            <TouchableOpacity onPress={acknowledge}>
              <Text style={[cs.noticeAction, { color: colors.accent }]}>OK</Text>
            </TouchableOpacity>
          </View>
        )}
        {invertedTimeline.length === 0 ? (
          <View style={cs.emptyContainer}>
            <View style={cs.emptyWrap}>
              <Text style={[cs.emptyText, { color: colors.textDim }]}>
                Messages and pix with {friend.username} are end-to-end encrypted and disappear 15
                minutes after they’re seen.
              </Text>
            </View>
            {peerTyping && <TypingIndicatorRow />}
          </View>
        ) : (
          <FlatList
            ref={listRef}
            inverted
            data={invertedTimeline}
            keyExtractor={item => item.id}
            style={cs.messageList}
            contentContainerStyle={cs.listContent}
            keyboardShouldPersistTaps="handled"
            keyboardDismissMode="on-drag"
            renderItem={({ item }) => <ChatMessageRow item={item} onOpenPix={handleOpenPix} />}
            onViewableItemsChanged={onViewableItemsChanged}
            viewabilityConfig={VIEWABILITY}
            // In an inverted FlatList, ListHeaderComponent renders at the visual bottom (offset 0).
            ListHeaderComponent={peerTyping ? <TypingIndicatorRow /> : undefined}
          />
        )}

        <ChatComposer onSend={handleSend} onTypingChange={handleTypingChange} />
      </KeyboardAvoidingView>
    </SafeAreaView>
  );
}

const cs = StyleSheet.create({
  container: { flex: 1 },
  messageList: { flex: 1, paddingHorizontal: 12 },
  // In an inverted FlatList, flex-end aligns short conversations to the visual top of the screen.
  listContent: { flexGrow: 1, justifyContent: 'flex-end', paddingVertical: 8 },
  emptyContainer: {
    flex: 1,
    paddingHorizontal: 12,
    paddingVertical: 8,
    justifyContent: 'space-between',
  },
  notice: {
    flexDirection: 'row',
    alignItems: 'center',
    gap: 16,
    paddingHorizontal: 16,
    paddingVertical: 10,
    borderBottomWidth: StyleSheet.hairlineWidth,
  },
  noticeText: { flex: 1, fontSize: 14 },
  noticeAction: { fontSize: 14, fontWeight: '700' },
  headerBtn: { paddingHorizontal: 4 },
  emptyWrap: { paddingHorizontal: 32, paddingTop: 48, alignItems: 'center' },
  emptyText: { fontSize: 13, textAlign: 'center', lineHeight: 19 },
});
