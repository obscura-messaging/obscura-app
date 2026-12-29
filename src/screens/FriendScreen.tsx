import React from 'react';
import { StyleSheet, Text, View } from 'react-native';
import { Avatar } from '../components/Avatar';
import { confirmAndRemoveFriend } from '../components/confirm';
import { Button, Screen } from '../components/ui';
import { verificationView } from '../domain/verification';
import { useFriend, useProfiles, useSignedIn } from '../state/store';
import type { RootStackScreenProps } from '../navigation/types';
import { useThemedStyles, type Theme } from '../theme';

export function FriendScreen({ route, navigation }: RootStackScreenProps<'Friend'>) {
  const fr = useThemedStyles(createStyles);
  const { userId, username } = route.params;
  const friend = useFriend(userId);
  const profile = useProfiles().find(p => p.userId === userId);
  const { role } = useSignedIn();

  if (friend === null) {
    return (
      <Screen padded>
        <Text style={fr.hint}>{username} is no longer a friend.</Text>
      </Screen>
    );
  }

  const remove = async () => {
    if (await confirmAndRemoveFriend(friend)) navigation.popToTop();
  };

  return (
    <Screen scroll padded>
      <View style={fr.heading}>
        <Avatar name={friend.username} size={88} />
        <Text style={fr.username}>{friend.username}</Text>
        {profile?.displayName ? <Text style={fr.profile}>{profile.displayName}</Text> : null}
        {profile?.bio ? <Text style={fr.profile}>{profile.bio}</Text> : null}
      </View>
      <Button
        label="Safety number"
        variant="secondary"
        onPress={() => navigation.navigate('SafetyNumber', { userId, username: friend.username })}
      />
      <Text style={fr.hint}>{verificationView(friend).title}</Text>
      {role === 'primary' ? (
        <Button label="Remove friend" variant="danger" onPress={remove} />
      ) : (
        <Text style={fr.hint}>Friends are removed from your primary device.</Text>
      )}
    </Screen>
  );
}

const createStyles = ({ colors }: Theme) =>
  StyleSheet.create({
    heading: { alignItems: 'center', gap: 6, marginBottom: 24 },
    username: { color: colors.text, fontSize: 22, fontWeight: '700', marginTop: 6 },
    profile: { color: colors.textSecondary, fontSize: 15, textAlign: 'center' },
    hint: { color: colors.textDim, fontSize: 14, marginTop: 8, marginBottom: 24 },
  });
